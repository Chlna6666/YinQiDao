use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use reqwest::{
    Url,
    cookie::{CookieStore, Jar},
    header::HeaderValue,
};

use super::http::PluginHttpRequest;
use crate::plugin::abi::{AuthPollResult, KeyValue};

const SMS_PATH: &str = "/weapi/sms/captcha/sent";
const LOGIN_PATH: &str = "/weapi/login/cellphone";
const MAX_AGE: Duration = Duration::from_secs(300);

tokio::task_local! {
    static SMS_HTTP: HttpSession;
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Send,
    Verify,
}

struct PendingSession {
    phone: u64,
    started: Instant,
    jar: Arc<Jar>,
}

#[derive(Clone, Default)]
pub(crate) struct SmsSession(Arc<tokio::sync::Mutex<Option<PendingSession>>>);

impl std::fmt::Debug for SmsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SmsSession([redacted])")
    }
}

impl SmsSession {
    pub(crate) async fn submit(
        &self,
        values: &[KeyValue],
        call: impl Future<Output = Result<AuthPollResult>>,
    ) -> Result<AuthPollResult> {
        let field = |key: &str| {
            values
                .iter()
                .find(|v| v.key == key)
                .map_or("", |v| v.value.trim())
        };
        let phone = match field("phone") {
            value if value.len() == 11 && value.bytes().all(|c| c.is_ascii_digit()) => {
                value.parse::<u64>().ok()
            }
            _ => None,
        };
        let Some(phone) = phone else {
            return call.await;
        };
        if field("anonymous") == "true" {
            return call.await;
        }
        if field("send_sms") == "true" {
            let mut pending = self.0.lock().await;
            *pending = None;
            let jar = Arc::new(Jar::default());
            let result = SMS_HTTP
                .scope(
                    HttpSession {
                        step: Step::Send,
                        jar: jar.clone(),
                    },
                    call,
                )
                .await;
            if matches!(result, Ok(AuthPollResult::Pending)) {
                *pending = Some(PendingSession {
                    phone,
                    started: Instant::now(),
                    jar,
                });
            }
            return result;
        }
        if !field("captcha").is_empty() && field("password").is_empty() {
            let pending = self.0.lock().await.take();
            if let Some(pending) =
                pending.filter(|p| p.phone == phone && p.started.elapsed() < MAX_AGE)
            {
                return SMS_HTTP
                    .scope(
                        HttpSession {
                            step: Step::Verify,
                            jar: pending.jar,
                        },
                        call,
                    )
                    .await;
            }
        }
        call.await
    }
}

struct HttpSession {
    step: Step,
    jar: Arc<Jar>,
}

pub(super) struct Capture {
    url: Url,
    jar: Arc<Jar>,
}

impl Capture {
    pub(super) fn capture<'a>(
        self,
        response_url: &Url,
        status: u16,
        cookies: impl Iterator<Item = &'a HeaderValue>,
    ) {
        if !(200..300).contains(&status) || response_url != &self.url {
            return;
        }
        let mut cookies = cookies
            .filter(|header| header.as_bytes().len() <= 4096)
            .take(16);
        self.jar.set_cookies(&mut cookies, &self.url);
    }
}

pub(super) fn active() -> bool {
    SMS_HTTP.try_with(|_| ()).is_ok()
}

pub(super) fn prepare(request: &mut PluginHttpRequest) -> Option<Capture> {
    if request.method != "POST" {
        return None;
    }
    let url = Url::parse(&request.url).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("music.163.com")
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    SMS_HTTP
        .try_with(|session| match (session.step, url.path()) {
            (Step::Send, SMS_PATH) => Some(Capture {
                url,
                jar: session.jar.clone(),
            }),
            (Step::Verify, LOGIN_PATH) => {
                if let Some(cookies) = session.jar.cookies(&url)
                    && let Ok(raw) = cookies.to_str()
                {
                    merge_cookies(request, raw);
                }
                None
            }
            _ => None,
        })
        .ok()
        .flatten()
}

fn merge_cookies(request: &mut PluginHttpRequest, from_server: &str) {
    let pairs = |cookies: &str| {
        cookies
            .split(';')
            .filter_map(|pair| {
                let (name, value) = pair.trim().split_once('=')?;
                Some((name.to_owned(), value.to_owned()))
            })
            .collect::<Vec<_>>()
    };
    let server = pairs(from_server);
    if server.is_empty() {
        return;
    }
    let mut merged = Vec::new();
    for header in &request.headers {
        if header.key.eq_ignore_ascii_case("cookie") {
            merged.extend(
                pairs(&header.value)
                    .into_iter()
                    .filter(|(name, _)| !server.iter().any(|(trusted, _)| name == trusted)),
            );
        }
    }
    merged.extend(server);
    request
        .headers
        .retain(|header| !header.key.eq_ignore_ascii_case("cookie"));
    request.headers.push(KeyValue {
        key: "Cookie".into(),
        value: merged
            .into_iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; "),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &str) -> PluginHttpRequest {
        PluginHttpRequest {
            method: "POST".into(),
            url: format!("https://music.163.com{path}"),
            headers: vec![KeyValue {
                key: "Cookie".into(),
                value: "platform=web; nonce=old".into(),
            }],
            body: vec![],
        }
    }

    #[tokio::test]
    async fn server_cookies_are_path_limited_and_do_not_escape_the_auth_scope() {
        let jar = Arc::new(Jar::default());
        let sms = &mut request(SMS_PATH);
        let url = Url::parse(&sms.url).unwrap();
        let headers = [
            HeaderValue::from_static("nonce=server; Secure; Path=/"),
            HeaderValue::from_static("sms_only=ignored; Secure; Path=/weapi/sms/"),
        ];
        SMS_HTTP
            .scope(
                HttpSession {
                    step: Step::Send,
                    jar: jar.clone(),
                },
                async {
                    prepare(sms).unwrap().capture(&url, 200, headers.iter());
                },
            )
            .await;
        let mut login = request(LOGIN_PATH);
        SMS_HTTP
            .scope(
                HttpSession {
                    step: Step::Verify,
                    jar,
                },
                async {
                    prepare(&mut login);
                    let mut other = request("/weapi/other");
                    prepare(&mut other);
                    assert_eq!(other.headers[0].value, "platform=web; nonce=old");
                },
            )
            .await;
        assert_eq!(login.headers[0].value, "platform=web; nonce=server");
        let mut outside = request(LOGIN_PATH);
        prepare(&mut outside);
        assert_eq!(outside.headers[0].value, "platform=web; nonce=old");
    }
    #[tokio::test]
    async fn a_challenge_only_reuses_server_state_for_the_same_number() {
        let session = SmsSession::default();
        let sms = |number: &str| {
            vec![
                KeyValue {
                    key: "phone".into(),
                    value: number.into(),
                },
                KeyValue {
                    key: "send_sms".into(),
                    value: "true".into(),
                },
            ]
        };
        let verify = |number: &str| {
            vec![
                KeyValue {
                    key: "phone".into(),
                    value: number.into(),
                },
                KeyValue {
                    key: "captcha".into(),
                    value: "123456".into(),
                },
            ]
        };
        async fn fake_send() -> Result<AuthPollResult> {
            let mut sms = request(SMS_PATH);
            let url = Url::parse(&sms.url).unwrap();
            let cookie = HeaderValue::from_static("nonce=server; Secure; Path=/");
            prepare(&mut sms)
                .unwrap()
                .capture(&url, 200, std::iter::once(&cookie));
            Ok(AuthPollResult::Pending)
        }
        async fn fake_login(expect: &str) -> Result<AuthPollResult> {
            let mut login = request(LOGIN_PATH);
            prepare(&mut login);
            assert_eq!(login.headers[0].value, expect);
            Ok(AuthPollResult::Pending)
        }
        session
            .submit(&sms("13800000000"), fake_send())
            .await
            .unwrap();
        session
            .submit(
                &verify("13900000000"),
                fake_login("platform=web; nonce=old"),
            )
            .await
            .unwrap();
        session
            .submit(&sms("13800000000"), fake_send())
            .await
            .unwrap();
        session
            .submit(
                &verify("13800000000"),
                fake_login("platform=web; nonce=server"),
            )
            .await
            .unwrap();
        session
            .submit(
                &verify("13800000000"),
                fake_login("platform=web; nonce=old"),
            )
            .await
            .unwrap();
    }
}
