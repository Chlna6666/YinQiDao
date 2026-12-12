//! Android plugin-host recovery when a TUN resolver returns only synthetic IPv4.
//! The resolver receives only the previously authorized public host name, never request data.

use super::{IpAddr, SocketAddr, ip_is_public};

pub(super) fn only_fake_ipv4(addresses: &[SocketAddr]) -> bool {
    !addresses.is_empty()
        && addresses.iter().all(|address| match address.ip() {
            IpAddr::V4(ip) => matches!(ip.octets(), [198, 18 | 19, _, _]),
            IpAddr::V6(_) => false,
        })
}

#[derive(serde::Deserialize)]
struct Question {
    name: String,
    #[serde(rename = "type")]
    kind: u16,
}

#[derive(serde::Deserialize)]
struct Answer {
    name: String,
    #[serde(rename = "type")]
    kind: u16,
    #[serde(rename = "TTL")]
    ttl: u64,
    data: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DnsAnswer {
    status: u8,
    #[serde(rename = "TC")]
    truncated: bool,
    question: Question,
    #[serde(default)]
    answer: Vec<Answer>,
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim_end_matches('.')
        .eq_ignore_ascii_case(b.trim_end_matches('.'))
}

fn public_records(host: &str, kind: u16, body: &[u8]) -> anyhow::Result<(Vec<SocketAddr>, u64)> {
    use anyhow::ensure;
    let reply: DnsAnswer = serde_json::from_slice(body)?;
    ensure!(
        reply.status == 0
            && !reply.truncated
            && reply.question.kind == kind
            && same_name(&reply.question.name, host),
        "加密 DNS 未返回本次查询的完整地址记录"
    );
    let mut current = host;
    let mut ttl = 30;
    for _ in 0..=8 {
        let records = reply
            .answer
            .iter()
            .filter(|row| same_name(&row.name, current));
        let mut addresses = Vec::new();
        let mut alias = None;
        for row in records {
            match row.kind {
                5 => {
                    anyhow::ensure!(alias.is_none(), "加密 DNS 返回多条 CNAME");
                    alias = Some(row.data.as_str());
                    ttl = ttl.min(row.ttl);
                }
                record_kind if record_kind == kind => {
                    if let Ok(ip) = row.data.parse::<IpAddr>() {
                        let matching_family = match ip {
                            IpAddr::V4(_) => kind == 1,
                            IpAddr::V6(ip) => kind == 28 && (ip.segments()[0] & 0xe000) == 0x2000,
                        };
                        if matching_family && ip_is_public(ip) {
                            addresses.push(SocketAddr::new(ip, 443));
                            ttl = ttl.min(row.ttl);
                        }
                    }
                }
                _ => {}
            }
        }
        if !addresses.is_empty() {
            ensure!(alias.is_none(), "加密 DNS 返回冲突的地址和 CNAME 记录");
            addresses.sort_unstable();
            addresses.dedup();
            return Ok((addresses, ttl));
        }
        let Some(next) = alias else { break };
        current = next;
    }
    anyhow::bail!("加密 DNS 未提供已校验的公网地址")
}

#[cfg(target_os = "android")]
pub(super) async fn recover_public_addresses(host: &str) -> anyhow::Result<Vec<SocketAddr>> {
    use super::{Client, Duration, HashMap, Instant, Mutex, Policy};
    use std::sync::OnceLock;

    const RESOLVER: &str = "dns.alidns.com";
    const MAX_BODY: usize = 8 * 1024;
    type Entries = HashMap<String, (Instant, Vec<SocketAddr>)>;
    static CACHE: OnceLock<Mutex<Entries>> = OnceLock::new();
    // The caller has already applied the manifest permission and user grant.
    anyhow::ensure!(is_dns_name(host), "无效公网 DNS 域名");
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(addresses) = cache.lock().ok().and_then(|entries| {
        entries
            .get(host)
            .and_then(|(expires, addresses)| (*expires > Instant::now()).then(|| addresses.clone()))
    }) {
        return Ok(addresses);
    }

    // Fixed bootstrap addresses avoid recursively resolving the DoH hostname to Fake-IP.
    // The connection still validates the resolver's TLS certificate and uses the OS network route.
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(4))
        .resolve_to_addrs(
            RESOLVER,
            &[([223, 5, 5, 5], 443).into(), ([223, 6, 6, 6], 443).into()],
        )
        .build()?;
    let (ipv4, ipv6) = tokio::join!(
        resolve_family(&client, host, "A", 1, MAX_BODY),
        resolve_family(&client, host, "AAAA", 28, MAX_BODY),
    );
    let mut addresses = Vec::new();
    let mut ttl = 30;
    for (resolved, record_ttl) in [ipv4, ipv6].into_iter().flatten() {
        addresses.extend(resolved);
        ttl = ttl.min(record_ttl);
    }
    anyhow::ensure!(!addresses.is_empty(), "加密 DNS 未提供可用公网地址");
    if ttl > 0
        && let Ok(mut entries) = cache.lock()
    {
        let now = Instant::now();
        entries.retain(|_, (expires, _)| *expires > now);
        if entries.len() < 64 || entries.contains_key(host) {
            entries.insert(
                host.to_owned(),
                (now + Duration::from_secs(ttl), addresses.clone()),
            );
        }
    }
    Ok(addresses)
}

fn is_dns_name(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.parse::<IpAddr>().is_err()
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

#[cfg(target_os = "android")]
async fn resolve_family(
    client: &super::Client,
    host: &str,
    record_type: &str,
    kind: u16,
    max_body: usize,
) -> anyhow::Result<(Vec<SocketAddr>, u64)> {
    let mut reply = client
        .get("https://dns.alidns.com/resolve")
        .query(&[("name", host), ("type", record_type)])
        .send()
        .await?
        .error_for_status()?;
    anyhow::ensure!(reply.status().is_success(), "加密 DNS 返回非成功状态");
    let mut body = Vec::new();
    while let Some(part) = reply.chunk().await? {
        anyhow::ensure!(
            body.len().saturating_add(part.len()) <= max_body,
            "加密 DNS 响应过大"
        );
        body.extend_from_slice(&part);
    }
    public_records(host, kind, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_is_not_triggered_by_private_mixed_or_empty_answers() {
        assert!(is_dns_name("u.y.qq.com"));
        assert!(!is_dns_name("127.0.0.1"));
        assert!(!is_dns_name("localhost"));
        assert!(!is_dns_name("not..valid"));
        let fake = "198.18.2.42:443".parse().unwrap();
        let private = "192.168.1.1:443".parse().unwrap();
        assert!(only_fake_ipv4(&[fake]));
        assert!(!only_fake_ipv4(&[fake, private]));
        assert!(!only_fake_ipv4(&[private]));
        assert!(!only_fake_ipv4(&[]));
    }

    #[test]
    fn ipv4_answers_are_bound_to_the_query_and_never_pin_lan_or_fake_ip() {
        let body = br#"{
          "Status":0,"TC":false,"Question":{"name":"music.163.com.","type":1},
          "Answer":[
            {"name":"music.163.com.","type":5,"TTL":12,"data":"cdn.example."},
            {"name":"cdn.example.","type":1,"TTL":90,"data":"127.0.0.1"},
            {"name":"cdn.example.","type":1,"TTL":90,"data":"198.18.1.2"},
            {"name":"cdn.example.","type":1,"TTL":90,"data":"8.8.4.4"},
            {"name":"unrelated.example.","type":1,"TTL":90,"data":"1.1.1.1"}
          ]
        }"#;
        let (addresses, ttl) = public_records("music.163.com", 1, body).unwrap();
        assert_eq!(
            addresses,
            vec!["8.8.4.4:443".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(ttl, 12);
        assert!(public_records("interface.music.163.com", 1, body).is_err());
        assert!(public_records("music.163.com", 28, body).is_err());
    }
}
