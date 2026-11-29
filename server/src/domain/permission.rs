//! The repository-access scope shared by every listing and link surface.
//!
//! The checks that read the database live in `crate::service::permission`: this
//! module holds only the value types, so `domain` stays free of repository and
//! infrastructure references.
use std::collections::{HashMap, HashSet};

/// Read/write ceiling a credential carries for one library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RepoCeiling {
    Read,
    Write,
}

impl RepoCeiling {
    /// Parse a persisted permission. Anything that is not exactly `"r"` is
    /// treated as `"rw"`: older WebDAV keys had no read-only spelling of their
    /// own, and an unrecognized value must not silently narrow to read.
    pub fn from_permission(permission: &str) -> Self {
        if permission == "r" {
            RepoCeiling::Read
        } else {
            RepoCeiling::Write
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RepoCeiling::Read => "r",
            RepoCeiling::Write => "rw",
        }
    }

    pub fn allows_write(self) -> bool {
        self == RepoCeiling::Write
    }
}

/// The libraries an account-wide operation may use, with the credential's
/// per-library ceiling.
///
/// A session (or a key bound to every library) is unrestricted; a bound key
/// narrows every listing to its own libraries and, on write paths, to the ones
/// whose binding is `"rw"`. Keeping the ceiling here is what stops a read-only
/// binding from widening later: a caller that needs write access asks
/// [`Self::allows_write`] or [`Self::filter_write`], never the read variant.
#[derive(Clone, Debug, Default)]
pub struct RepoScope(Option<HashMap<String, RepoCeiling>>);

impl RepoScope {
    /// No narrowing: every library the account can reach, at write level unless
    /// the route's capability itself is read-only.
    pub fn all() -> Self {
        Self(None)
    }

    /// Narrow to explicit bindings, preserving each library's ceiling.
    pub fn from_bindings(bindings: impl IntoIterator<Item = (String, RepoCeiling)>) -> Self {
        Self(Some(bindings.into_iter().collect()))
    }

    pub fn allows_read(&self, repo_id: &str) -> bool {
        match &self.0 {
            None => true,
            Some(grants) => grants.contains_key(repo_id),
        }
    }

    pub fn allows_write(&self, repo_id: &str) -> bool {
        match &self.0 {
            None => true,
            Some(grants) => grants
                .get(repo_id)
                .is_some_and(|ceiling| ceiling.allows_write()),
        }
    }

    /// Keep only the ids this scope may read.
    pub fn filter_read(&self, ids: HashSet<String>) -> HashSet<String> {
        match &self.0 {
            None => ids,
            Some(grants) => ids
                .into_iter()
                .filter(|id| grants.contains_key(id))
                .collect(),
        }
    }

    /// Keep only the ids this scope may write.
    pub fn filter_write(&self, ids: HashSet<String>) -> HashSet<String> {
        match &self.0 {
            None => ids,
            Some(grants) => ids
                .into_iter()
                .filter(|id| grants.get(id).is_some_and(|ceiling| ceiling.allows_write()))
                .collect(),
        }
    }

    /// Whether this scope imposes any restriction at all.
    pub fn is_unrestricted(&self) -> bool {
        self.0.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> RepoScope {
        RepoScope::from_bindings([
            ("read".to_string(), RepoCeiling::Read),
            ("write".to_string(), RepoCeiling::Write),
        ])
    }

    #[test]
    fn unrestricted_scopes_allow_reads_and_writes() {
        let scope = RepoScope::all();
        assert!(scope.allows_read("anything"));
        assert!(scope.allows_write("anything"));
        assert!(scope.is_unrestricted());
    }

    #[test]
    fn bindings_keep_their_read_write_ceiling() {
        let scope = scope();
        assert!(scope.allows_read("read"));
        assert!(!scope.allows_write("read"));
        assert!(scope.allows_read("write"));
        assert!(scope.allows_write("write"));
        assert!(!scope.allows_read("other"));
        assert!(!scope.is_unrestricted());
    }

    #[test]
    fn filters_apply_the_matching_ceiling() {
        let scope = scope();
        let all: HashSet<String> = ["read", "write", "other"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let readable = scope.filter_read(all.clone());
        assert!(readable.contains("read"));
        assert!(readable.contains("write"));
        assert!(!readable.contains("other"));

        let writable = scope.filter_write(all);
        assert!(!writable.contains("read"));
        assert!(writable.contains("write"));
        assert!(!writable.contains("other"));
    }

    #[test]
    fn an_empty_binding_set_denies_everything() {
        let scope = RepoScope::from_bindings([]);
        assert!(!scope.allows_read("anything"));
        assert!(!scope.allows_write("anything"));
    }

    #[test]
    fn ceilings_round_trip_through_their_stored_form() {
        assert_eq!(RepoCeiling::from_permission("r"), RepoCeiling::Read);
        assert_eq!(RepoCeiling::from_permission("rw"), RepoCeiling::Write);
        assert_eq!(RepoCeiling::from_permission("read"), RepoCeiling::Write);
        assert_eq!(RepoCeiling::Read.as_str(), "r");
        assert_eq!(RepoCeiling::Write.as_str(), "rw");
        assert!(!RepoCeiling::Read.allows_write());
        assert!(RepoCeiling::Write.allows_write());
    }
}
