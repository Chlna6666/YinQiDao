//! Route-scoped discovery composition. Mixing changes presentation, never the
//! account that supplies a track or playlist.
use super::{FEATURE_CARD_COUNT, fallback_online_route, home_online_loading};
use crate::{
    plugin::abi::{CollectionRecommendationItem, MediaCollectionRef, PluginRoute, RemoteTrack},
    ui::shell::MusicApp,
};
use std::{
    borrow::Cow,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

pub(in crate::ui) type PreviewKey = (String, String, String, MediaCollectionRef);

pub(in crate::ui) fn preview_key(
    route: &PluginRoute,
    collection: &MediaCollectionRef,
) -> PreviewKey {
    (
        route.plugin_id.clone(),
        route.provider_id.clone(),
        route.account_id.clone(),
        collection.clone(),
    )
}

pub(super) struct SourceFeed<'a> {
    pub route: Cow<'a, PluginRoute>,
    pub label: &'a str,
    daily: &'a [RemoteTrack],
    playlists: &'a [CollectionRecommendationItem],
    new: &'a [RemoteTrack],
}

impl SourceFeed<'_> {
    fn has_content(&self) -> bool {
        !(self.daily.is_empty() && self.playlists.is_empty() && self.new.is_empty())
    }
}

pub(super) struct HomeFeed<'a> {
    sources: Vec<SourceFeed<'a>>,
    seed: u64,
    pub mixed: bool,
    pub loading: bool,
}

impl<'a> HomeFeed<'a> {
    pub fn new(app: &'a MusicApp) -> Self {
        let mut sources = Vec::new();
        let mut loading = false;
        let mut showing_primary = false;
        for source in &app.home_sources {
            if app.home_source_filter.as_ref().is_some_and(|key| {
                key.0 != source.route.plugin_id || key.1 != source.route.provider_id
            }) {
                continue;
            }
            if app
                .online_route
                .as_ref()
                .is_some_and(|route| source.matches(route))
            {
                showing_primary = true;
                loading |= home_online_loading(app);
                sources.push(Self::primary(
                    app,
                    Cow::Borrowed(&source.route),
                    &source.label,
                ));
            } else {
                loading |= app
                    .home_source_pending
                    .iter()
                    .any(|(plugin, provider, account)| {
                        plugin == &source.route.plugin_id
                            && provider == &source.route.provider_id
                            && account == &source.route.account_id
                    });
                if let Some(catalog) = app
                    .home_source_catalogs
                    .iter()
                    .find(|catalog| source.matches(&catalog.route))
                {
                    sources.push(SourceFeed {
                        route: Cow::Borrowed(&source.route),
                        label: &source.label,
                        daily: &catalog.daily_tracks,
                        playlists: &catalog.recommended_playlists,
                        new: &catalog.new_tracks,
                    });
                }
            }
        }
        // A warm launch can show the last exact route before account summaries arrive.
        if !showing_primary && app.home_sources.is_empty() && app.home_source_filter.is_none() {
            let route = app
                .online_route
                .as_ref()
                .map(Cow::Borrowed)
                .unwrap_or_else(|| Cow::Owned(fallback_online_route(app)));
            loading |= home_online_loading(app);
            sources.push(Self::primary(app, route, ""));
        }
        sources.sort_by_key(|source| {
            rank(
                app.home_mix_seed,
                0,
                (
                    &source.route.plugin_id,
                    &source.route.provider_id,
                    &source.route.account_id,
                ),
            )
        });
        let mixed = app.home_source_filter.is_none() && app.home_sources.len() > 1;
        Self {
            sources,
            seed: app.home_mix_seed,
            mixed,
            loading,
        }
    }

    fn primary(app: &'a MusicApp, route: Cow<'a, PluginRoute>, label: &'a str) -> SourceFeed<'a> {
        SourceFeed {
            route,
            label,
            daily: app.home_daily_tracks(),
            playlists: app.home_playlists(),
            new: app.home_new_tracks(),
        }
    }

    pub fn has_content(&self) -> bool {
        self.sources.iter().any(SourceFeed::has_content)
    }

    pub fn playlists(
        &self,
        limit: usize,
    ) -> Vec<(&SourceFeed<'a>, &'a CollectionRecommendationItem)> {
        self.mix(
            1,
            limit,
            |source| source.playlists,
            |item| &item.collection.source,
        )
    }

    pub fn tracks(&self, limit: usize) -> Vec<(&SourceFeed<'a>, &'a RemoteTrack)> {
        self.mix(
            2,
            limit,
            |source| {
                if source.daily.is_empty() {
                    source.new
                } else {
                    source.daily
                }
            },
            |item| &item.source.source_id,
        )
    }

    fn mix<T, K: Hash + Eq + 'a>(
        &self,
        section: usize,
        limit: usize,
        items: impl Fn(&SourceFeed<'a>) -> &'a [T],
        id: impl Fn(&'a T) -> &'a K,
    ) -> Vec<(&SourceFeed<'a>, &'a T)> {
        let buckets = self
            .sources
            .iter()
            .map(|source| {
                let mut sampled: Vec<_> = items(source).iter().take(32).collect();
                if self.mixed {
                    sampled.sort_by_key(|item| rank(self.seed, section, id(item)));
                }
                let mut seen = std::collections::HashSet::new();
                sampled.retain(|item| seen.insert(id(item)));
                (source, sampled.into_iter())
            })
            .collect();
        interleave(buckets, limit)
    }

    pub fn features(&self) -> Vec<(usize, Feature<'_, 'a>)> {
        let mut priority = vec![0usize; self.sources.len()];
        let mut used = std::collections::HashSet::new();
        (0..FEATURE_CARD_COUNT)
            .filter_map(|slot| {
                let (source_index, content) = self
                    .sources
                    .iter()
                    .enumerate()
                    .filter_map(|(index, source)| {
                        let content = self.feature_content(source, slot, &used, index)?;
                        Some((index, content))
                    })
                    .min_by_key(|(i, _)| (priority[*i], rank(self.seed, slot + 5, i)))?;
                priority[source_index] += 1;
                used.insert((source_index, content.identity()));
                if let FeatureContent::Daily(tracks) = content {
                    used.insert((
                        source_index,
                        FeatureIdentity::Song(&tracks[0].source.source_id),
                    ));
                }
                Some((
                    slot,
                    Feature {
                        feed: &self.sources[source_index],
                        content,
                    },
                ))
            })
            .collect()
    }

    fn feature_content(
        &self,
        source: &SourceFeed<'a>,
        slot: usize,
        used: &std::collections::HashSet<(usize, FeatureIdentity<'a>)>,
        source_index: usize,
    ) -> Option<FeatureContent<'a>> {
        match slot {
            0 => (!source.daily.is_empty()).then_some(FeatureContent::Daily(source.daily)),
            2 | 5 => {
                let items = source.playlists.iter().take(32).filter(|item| {
                    !used.contains(&(
                        source_index,
                        FeatureIdentity::Playlist(&item.collection.source),
                    ))
                });
                let item = if self.mixed {
                    items.min_by_key(|item| rank(self.seed, 3, &item.collection.source))
                } else {
                    items.into_iter().next()
                }?;
                Some(FeatureContent::Playlist(item))
            }
            _ => {
                let preview = if slot == 4 || source.daily.is_empty() {
                    source.new
                } else {
                    source.daily
                };
                let tracks = preview.iter().take(32).filter(|track| {
                    !used.contains(&(source_index, FeatureIdentity::Song(&track.source.source_id)))
                });
                let track = if self.mixed {
                    tracks.min_by_key(|track| rank(self.seed, 4, &track.source.source_id))
                } else {
                    tracks.into_iter().next()
                }?;
                Some(FeatureContent::Song { track, preview })
            }
        }
    }
}

pub(super) struct Feature<'b, 'a> {
    pub feed: &'b SourceFeed<'a>,
    pub content: FeatureContent<'a>,
}

#[derive(Clone, Copy)]
pub(super) enum FeatureContent<'a> {
    Daily(&'a [RemoteTrack]),
    Song {
        track: &'a RemoteTrack,
        preview: &'a [RemoteTrack],
    },
    Playlist(&'a CollectionRecommendationItem),
}

#[derive(Hash, PartialEq, Eq)]
enum FeatureIdentity<'a> {
    Daily,
    Song(&'a str),
    Playlist(&'a MediaCollectionRef),
}

impl<'a> FeatureContent<'a> {
    fn identity(self) -> FeatureIdentity<'a> {
        match self {
            Self::Daily(_) => FeatureIdentity::Daily,
            Self::Song { track, .. } => FeatureIdentity::Song(&track.source.source_id),
            Self::Playlist(item) => FeatureIdentity::Playlist(&item.collection.source),
        }
    }
}

fn rank(seed: u64, salt: usize, key: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    (seed, salt, key).hash(&mut hasher);
    hasher.finish()
}

fn interleave<S: Copy, T>(
    mut buckets: Vec<(S, impl Iterator<Item = T>)>,
    limit: usize,
) -> Vec<(S, T)> {
    let mut result = Vec::with_capacity(limit);
    while result.len() < limit {
        let previous = result.len();
        for (source, bucket) in &mut buckets {
            if let Some(item) = bucket.next() {
                result.push((*source, item));
                if result.len() == limit {
                    break;
                }
            }
        }
        if result.len() == previous {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_gives_each_source_a_turn_and_skips_an_empty_source() {
        let routes = [
            ("qq", vec![1, 2, 3]),
            ("empty", vec![]),
            ("netease", vec![4]),
        ];
        let buckets = routes
            .into_iter()
            .map(|(route, items)| (route, items.into_iter()))
            .collect();
        assert_eq!(
            interleave(buckets, 3),
            [("qq", 1), ("netease", 4), ("qq", 2)]
        );
    }

    fn track(provider: &str, id: &str) -> RemoteTrack {
        RemoteTrack {
            source: crate::plugin::abi::SourceTrackRef {
                provider_id: provider.into(),
                source_id: id.into(),
            },
            title: id.into(),
            ..RemoteTrack::default()
        }
    }

    fn source<'a>(provider: &'a str, daily: &'a [RemoteTrack]) -> SourceFeed<'a> {
        SourceFeed {
            route: Cow::Owned(PluginRoute {
                plugin_id: format!("{provider}-plugin"),
                provider_id: provider.into(),
                account_id: format!("{provider}-account"),
                priority: 0,
                is_default: true,
            }),
            label: provider,
            daily,
            new: daily,
            playlists: &[],
        }
    }

    #[test]
    fn overlapping_ids_do_not_mix_up_accounts_or_duplicate_a_source() {
        let a = [track("qq", "17"), track("qq", "17"), track("qq", "18")];
        let b = [track("netease", "17")];
        let feed = HomeFeed {
            seed: 91,
            mixed: true,
            loading: false,
            sources: vec![source("qq", &a), source("netease", &b)],
        };
        let rows = feed.tracks(12);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].0.route.account_id, "netease-account");
        assert!(
            rows.iter()
                .all(|(feed, track)| feed.route.provider_id == track.source.provider_id)
        );
        let cards = feed.features();
        assert!(
            cards
                .iter()
                .any(|(_, card)| card.feed.route.provider_id == "qq")
        );
        assert!(
            cards
                .iter()
                .any(|(_, card)| card.feed.route.provider_id == "netease")
        );
    }

    #[test]
    fn hero_does_not_reuse_the_daily_mix_cover_track_as_a_song_card() {
        let daily = [track("qq", "head"), track("qq", "second")];
        let feed = HomeFeed {
            seed: 91,
            mixed: false,
            loading: false,
            sources: vec![source("qq", &daily)],
        };
        let cards = feed.features();
        assert!(cards.iter().any(|(_, card)| match card.content {
            FeatureContent::Song { track, .. } => track.source.source_id == "second",
            _ => false,
        }));
        assert!(!cards.iter().any(|(_, card)| match card.content {
            FeatureContent::Song { track, .. } => track.source.source_id == "head",
            _ => false,
        }));
    }

    #[test]
    fn sample_order_is_stable_within_a_session() {
        let order = |seed| {
            let mut items = [1, 2, 3, 4, 5, 6];
            items.sort_by_key(|item| rank(seed, 1, item));
            items
        };
        assert_eq!(order(91), order(91));
        assert_ne!(order(91), order(92));
    }
}
