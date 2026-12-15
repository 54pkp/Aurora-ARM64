//! Identity of a requested release, not the version installed on disk.
//! Keep exact PICS branch spelling and all 64 bits of the build ID.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize)]
pub struct Release {
    pub branch: String,
    pub build_id: u64,
}

impl Release {
    pub fn lookup(branch: &str, branches: &[model::Branch]) -> Option<Self> {
        let mut exact = branches.iter().filter(|b| b.name == branch);
        let b = exact.next()?;
        if exact.next().is_some() || b.password || b.build_id == 0 || branch.is_empty() || branch.trim() != branch {
            return None;
        }
        Some(Self { branch: branch.to_owned(), build_id: b.build_id })
    }

    pub fn valid_for(&self, branch: &str) -> bool {
        self.branch == branch && !branch.is_empty() && branch.trim() == branch && self.build_id != 0
    }
}

/// A legacy marker, damaged metadata, or an unverified candidate is
/// deliberately not evidence of a new release.
pub fn blocked(previous: Option<&Release>, proposed: Option<&Release>) -> bool {
    match (previous, proposed) {
        (Some(a), Some(b)) if a.valid_for(&a.branch) && b.valid_for(&b.branch) => a == b,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(name: &str, build_id: u64) -> model::Branch {
        model::Branch { name: name.into(), build_id, ..Default::default() }
    }

    #[test]
    fn cancellation_is_scoped_to_exact_branch_and_full_build_id() {
        let a = Release::lookup("beta", &[branch("beta", 7)]).unwrap();
        let b = Release::lookup("beta", &[branch("beta", (1 << 32) + 7)]).unwrap();
        let public = Release::lookup("public", &[branch("public", 7)]).unwrap();
        assert!(blocked(Some(&a), Some(&a)));
        assert!(!blocked(Some(&a), Some(&b)));
        assert!(!blocked(Some(&a), Some(&public)));
        assert!(blocked(None, Some(&b)));
        assert!(blocked(Some(&a), None));
        assert!(blocked(None, None));
    }

    #[test]
    fn no_public_fallback_or_guessed_build() {
        let mut locked = branch("beta", 20);
        locked.password = true;
        for list in [
            vec![], vec![branch("public", 1)], vec![branch("Beta", 1)],
            vec![branch("beta", 0)], vec![locked],
            vec![branch("beta", 7), branch("beta", 8)],
        ] {
            assert!(Release::lookup("beta", &list).is_none());
        }
        assert!(Release::lookup("", &[branch("", 8)]).is_none());
        assert!(Release::lookup("beta ", &[branch("beta ", 8)]).is_none());
    }
}
