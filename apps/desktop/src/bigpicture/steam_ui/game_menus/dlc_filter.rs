//! Display-only DLC projection; the caller keeps the complete review corpus.
use model::AppId;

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

pub(super) fn project(rows: &[(AppId,String)], bytes: &[Option<u64>], query: &str, sort: Sort) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let mut indices: Vec<_> = rows.iter().enumerate().filter(|(_, (id,name))|
        query.is_empty() || name.to_lowercase().contains(&query) || id.to_string() == query)
        .map(|(index,_)|index).collect();
    indices.sort_by(|&a,&b| {
        let (aid,an)=&rows[a]; let (bid,bn)=&rows[b];
        let name=|| an.to_lowercase().cmp(&bn.to_lowercase());
        let order=match sort {
            Sort::NameAsc => name(),
            Sort::NameDesc => name().reverse(),
            // A missing/ambiguous size never acts like 0 bytes.
            Sort::DiskDesc => bytes.get(b).copied().flatten().cmp(&bytes.get(a).copied().flatten()).then_with(name),
        };
        order.then_with(||aid.cmp(bid))
    });
    indices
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
}
