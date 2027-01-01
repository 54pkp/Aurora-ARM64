//! Display-only DLC projection; the caller keeps the complete review corpus.
use model::AppId;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Sort {
    #[default]
    NameAsc,
    NameDesc,
    DiskDesc,
}
impl Sort {
    pub(super) fn next(self) -> Self {
        match self { Self::NameAsc => Self::NameDesc, Self::NameDesc => Self::DiskDesc, Self::DiskDesc => Self::NameAsc }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status { Unloaded, Empty, Available, NoMatch }

pub(super) fn status(loaded: bool, full: usize, matching: usize) -> Status {
    if !loaded { Status::Unloaded }
    else if full == 0 { Status::Empty }
    else if matching == 0 { Status::NoMatch }
    else { Status::Available }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PreparedRow {
    id: AppId,
    lower_name: String,
}

type CorpusKey = (usize, u64, Option<AppId>, Option<AppId>);

fn hash_corpus(rows: &[(AppId, String)]) -> CorpusKey {
    let mut hasher = DefaultHasher::new();
    rows.len().hash(&mut hasher);
    for (id, name) in rows {
        id.hash(&mut hasher);
        name.hash(&mut hasher);
    }
    (
        rows.len(),
        hasher.finish(),
        rows.first().map(|r| r.0),
        rows.last().map(|r| r.0),
    )
}

fn hash_bytes(bytes: &[Option<u64>]) -> (usize, u64) {
    let mut hasher = DefaultHasher::new();
    bytes.len().hash(&mut hasher);
    for b in bytes {
        b.hash(&mut hasher);
    }
    (bytes.len(), hasher.finish())
}

fn project_prepared(
    prepared: &[PreparedRow],
    bytes: &[Option<u64>],
    query: &str,
    sort: Sort,
) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let query_id = (!query.is_empty())
        .then(|| query.parse::<AppId>().ok())
        .flatten()
        .filter(|id| id.to_string() == query);
    let mut indices: Vec<_> = prepared
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            query.is_empty()
                || row.lower_name.contains(&query)
                || query_id == Some(row.id)
        })
        .map(|(index, _)| index)
        .collect();
    indices.sort_by(|&a, &b| {
        let pa = &prepared[a];
        let pb = &prepared[b];
        let name = || pa.lower_name.cmp(&pb.lower_name);
        let order = match sort {
            Sort::NameAsc => name(),
            Sort::NameDesc => name().reverse(),
            // A missing/ambiguous size never acts like 0 bytes.
            Sort::DiskDesc => bytes
                .get(b)
                .copied()
                .flatten()
                .cmp(&bytes.get(a).copied().flatten())
                .then_with(name),
        };
        order.then_with(|| pa.id.cmp(&pb.id))
    });
    indices
}

/// Cached display-only DLC projection with precomputed lowercase sort keys.
/// Steady frames return an `Arc<[usize]>` clone with zero re-sorting and zero
/// per-row heap allocations.
#[derive(Clone, Debug, Default)]
pub(super) struct ProjectionCache {
    corpus_key: Option<CorpusKey>,
    prepared: Vec<PreparedRow>,
    projection_key: Option<(CorpusKey, (usize, u64), Sort, String)>,
    indices: Arc<[usize]>,
    presented_rows: u64,
    #[cfg(test)]
    rebuilds: u64,
    #[cfg(test)]
    corpus_rebuilds: u64,
}

impl ProjectionCache {
    pub(super) fn project(
        &mut self,
        rows: &[(AppId, String)],
        bytes: &[Option<u64>],
        query: &str,
        sort: Sort,
    ) -> Arc<[usize]> {
        let corpus_key = hash_corpus(rows);
        if self.corpus_key != Some(corpus_key) || self.prepared.len() != rows.len() {
            self.prepared.clear();
            self.prepared.reserve(rows.len());
            for (id, name) in rows {
                self.prepared.push(PreparedRow {
                    id: *id,
                    lower_name: name.to_lowercase(),
                });
            }
            self.corpus_key = Some(corpus_key);
            self.projection_key = None;
            #[cfg(test)]
            {
                self.corpus_rebuilds = self.corpus_rebuilds.saturating_add(1);
            }
        }
        let bytes_key = if sort == Sort::DiskDesc {
            hash_bytes(bytes)
        } else {
            (0, 0)
        };
        if self.projection_key.as_ref().is_some_and(|(ck, bk, cached_sort, cached_query)| {
            *ck == corpus_key
                && *bk == bytes_key
                && *cached_sort == sort
                && cached_query == query
        }) {
            return Arc::clone(&self.indices);
        }
        let indices = project_prepared(&self.prepared, bytes, query, sort);
        // Keep the row action witness bound to what was painted, not only
        // to numeric offsets into a corpus that can be replaced in place.
        let mut presented = DefaultHasher::new();
        indices.len().hash(&mut presented);
        for &index in &indices {
            rows[index].hash(&mut presented);
        }
        self.presented_rows = presented.finish();
        let shared: Arc<[usize]> = Arc::from(indices);
        self.indices = Arc::clone(&shared);
        self.projection_key = Some((corpus_key, bytes_key, sort, query.to_owned()));
        #[cfg(test)]
        {
            self.rebuilds = self.rebuilds.saturating_add(1);
        }
        shared
    }

    pub(super) fn presented_rows(&self) -> u64 {
        self.presented_rows
    }

    #[cfg(test)]
    pub(super) fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    #[cfg(test)]
    pub(super) fn corpus_rebuilds(&self) -> u64 {
        self.corpus_rebuilds
    }
}

#[cfg(test)]
pub(super) fn project(rows: &[(AppId,String)], bytes: &[Option<u64>], query: &str, sort: Sort) -> Vec<usize> {
    let prepared: Vec<_> = rows
        .iter()
        .map(|(id, name)| PreparedRow { id: *id, lower_name: name.to_lowercase() })
        .collect();
    project_prepared(&prepared, bytes, query, sort)
}

pub(super) fn restore_anchor(anchor: Option<AppId>, rows:&[(AppId,String)], indices:&[usize]) -> Option<AppId> {
    anchor.filter(|id|indices.iter().any(|&idx| rows.get(idx).is_some_and(|row|row.0==*id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m25f_dlc_projection_preserves_full_corpus_and_proven_sizes() {
        let full=vec![(13,"Alpha".into()),(11,"alpha".into()),(12,"\u{8ffd}\u{52a0} \u{1f600}".into()),(14,"Beta".into())];
        let before=full.clone();
        let sizes=[Some(8),None,Some(40),Some(8)];
        let ids=|query,sort|project(&full,&sizes,query,sort).into_iter().map(|i|full[i].0).collect::<Vec<_>>();
        assert_eq!(ids("ALPHA",Sort::NameAsc),[11,13]);
        assert_eq!(ids("",Sort::NameDesc),[12,14,11,13]);
        assert_eq!(Sort::NameAsc.next().next().next(),Sort::NameAsc);
        assert_eq!(ids("12",Sort::NameAsc),[12]);
        assert_eq!(ids("\u{8ffd}\u{52a0}",Sort::NameAsc),[12]);
        assert_eq!(ids("",Sort::DiskDesc),[12,13,14,11]);
        assert_eq!(ids("missing",Sort::NameAsc),Vec::<u32>::new());
        assert_eq!(full,before);
        assert_eq!(restore_anchor(Some(11),&full,&project(&full,&sizes,"Beta",Sort::NameAsc)),None);
        assert_eq!(restore_anchor(Some(11),&full,&project(&full,&sizes,"",Sort::DiskDesc)),Some(11));
        assert_eq!(status(false,0,0),Status::Unloaded);
        assert_eq!(status(true,0,0),Status::Empty);
        assert_eq!(status(true,4,0),Status::NoMatch);
        assert_eq!(status(true,4,1),Status::Available);
    }

    #[test]
    fn w53_m43f_dlc_presentation_distinguishes_same_indices() {
        let mut rows = vec![
            (11, "Hidden".into()),
            (12, "\u{6269}\u{5c55}\u{4e00}".repeat(18)),
            (13, "\u{6269}\u{5c55}\u{4e8c}".repeat(18)),
        ];
        let query = "\u{6269}\u{5c55}";
        let mut cache = ProjectionCache::default();
        let original = cache.project(&rows, &[], query, Sort::NameAsc);
        let witness = cache.presented_rows();
        assert_eq!(original.len(), 2);

        // An in-place replacement keeps all offsets and geometry plausible.
        // The visible actions must nevertheless require fresh proof.
        rows[2].0 = 14;
        let replaced = cache.project(&rows, &[], query, Sort::NameAsc);
        assert_eq!(original, replaced);
        assert_ne!(witness, cache.presented_rows());

        let replacement_witness = cache.presented_rows();
        rows[0].1 = "Still hidden".into();
        let unchanged = cache.project(&rows, &[], query, Sort::NameAsc);
        assert_eq!(unchanged, replaced);
        assert_eq!(replacement_witness, cache.presented_rows());

        rows[2].1.push_str(" renamed");
        assert_eq!(cache.project(&rows, &[], query, Sort::NameAsc), replaced);
        assert_ne!(replacement_witness, cache.presented_rows());

        let no_match = cache.project(&rows, &[], "unmatched", Sort::NameAsc);
        assert_eq!(restore_anchor(Some(12), &rows, &no_match), None);
        let cleared = cache.project(&rows, &[], "", Sort::NameAsc);
        assert_eq!(restore_anchor(Some(12), &rows, &cleared), Some(12));
    }

    #[test]
    fn m29yd_projection_cache_builds_once_across_60_steady_frames_for_500_dlcs() {
        let rows: Vec<(AppId, String)> = (0..500u32)
            .map(|i| {
                let prefix = match i % 5 {
                    0 => "Expansion",
                    1 => "扩展内容",
                    2 => "Дополнение",
                    3 => "Contenu",
                    _ => "Contenido",
                };
                (10_000 + i, format!("{prefix} Pack {:03}", 500 - i))
            })
            .collect();
        let mut sizes: Vec<Option<u64>> = (0..500u64)
            .map(|i| if i % 7 == 0 { None } else { Some((i + 1) * 1024) })
            .collect();
        let mut cache = ProjectionCache::default();
        let first = cache.project(&rows, &sizes, "", Sort::DiskDesc);
        assert_eq!(first.as_ref(), project(&rows, &sizes, "", Sort::DiskDesc).as_slice());
        assert_eq!(cache.rebuilds(), 1);
        assert_eq!(cache.corpus_rebuilds(), 1);

        for _ in 0..59 {
            let next = cache.project(&rows, &sizes, "", Sort::DiskDesc);
            assert!(Arc::ptr_eq(&first, &next));
        }
        assert_eq!(cache.rebuilds(), 1, "60 steady frames must rebuild projection only once");
        assert_eq!(cache.corpus_rebuilds(), 1, "lowercase corpus keys must build only once");

        // Changing query or sort reuses lowercase corpus without re-lowering.
        let filtered = cache.project(&rows, &sizes, "PACK 042", Sort::NameAsc);
        assert_eq!(filtered.as_ref(), project(&rows, &sizes, "PACK 042", Sort::NameAsc).as_slice());
        assert_eq!(cache.rebuilds(), 2);
        assert_eq!(cache.corpus_rebuilds(), 1);

        // Numeric query matches exact decimal AppId without leading zeros.
        let by_id = cache.project(&rows, &sizes, "10042", Sort::NameAsc);
        assert_eq!(by_id.len(), 1);
        assert_eq!(rows[by_id[0]].0, 10042);
        assert!(cache.project(&rows, &sizes, "010042", Sort::NameAsc).is_empty());

        // Disk size update triggers rebuild in DiskDesc mode.
        let before_disk = cache.project(&rows, &sizes, "", Sort::DiskDesc);
        let rebuilds_before = cache.rebuilds();
        sizes[0] = Some(999_999_999);
        let after_disk = cache.project(&rows, &sizes, "", Sort::DiskDesc);
        assert_eq!(cache.rebuilds(), rebuilds_before + 1);
        assert_eq!(after_disk[0], 0);
        assert_ne!(before_disk[0], 0);
    }
}
