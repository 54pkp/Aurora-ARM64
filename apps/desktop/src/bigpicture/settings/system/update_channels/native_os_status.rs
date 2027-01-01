//! Previous rpm-ostree cache evidence, not authority to check or install.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct NativeCachedHint {
    pub(super) version: String,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn within_observation_window(
    started: std::time::Instant, finished: std::time::Instant, limit: std::time::Duration,
    wake_before: u64, wake_after: u64,
) -> bool {
    wake_before == wake_after
        && finished.checked_duration_since(started).is_some_and(|age| age < limit)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod proof {
    use super::NativeCachedHint;
    use super::super::valid_version;

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(in super::super) struct BootIdentity {
        pub(super) boot_id: String,
        pub(super) osname: String,
        pub(super) checksum: String,
    }

    fn checksum(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    fn osname(s: &str) -> bool {
        !s.is_empty() && s.len() <= 64
            && s.as_bytes()[0].is_ascii_alphanumeric()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    }

    fn boot_id(s: &str) -> bool {
        s.len() == 36 && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) { b == b'-' }
            else { b.is_ascii_digit() || (b'a'..=b'f').contains(&b) }
        }) && s.bytes().any(|b| b != b'0' && b != b'-')
    }

    impl BootIdentity {
        pub(in super::super) fn new(boot_id_text: &str, name: &str, hash: &str) -> Option<Self> {
            (boot_id(boot_id_text) && osname(name) && checksum(hash)).then(|| Self {
                boot_id: boot_id_text.to_owned(), osname: name.to_owned(), checksum: hash.to_owned(),
            })
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct Owner {
        pub(super) bus_id: String,
        pub(super) unique: String,
        pub(super) uid: u32,
    }

    impl Owner {
        fn valid(&self) -> bool {
            self.uid == 0 && self.bus_id.len() == 32
                && self.bus_id.bytes().all(|b| b.is_ascii_hexdigit())
                && self.unique.len() <= 255
                && self.unique.strip_prefix(':').is_some_and(|name| {
                    name.contains('.') && name.split('.').all(|part|
                        !part.is_empty() && part.bytes().all(|b|
                            b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
                })
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct Deployment {
        pub(super) booted: bool,
        pub(super) osname: String,
        pub(super) checksum: String,
        pub(super) version: String,
        pub(super) origin: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct CachedUpdate {
        pub(super) update_sha256: String,
        pub(super) osname: String,
        pub(super) checksum: String,
        pub(super) version: String,
        pub(super) origin: String,
        pub(super) ref_has_new_commit: bool,
    }

    fn origin(s: &str) -> bool {
        !s.is_empty() && s.len() <= 1024 && s.bytes().all(|b| b.is_ascii_graphic())
    }

    fn booted_matches(boot: &BootIdentity, deployment: &Deployment) -> bool {
        deployment.booted && deployment.osname == boot.osname
            && deployment.checksum == boot.checksum
            && valid_version(&deployment.version) && origin(&deployment.origin)
    }

    fn hint(boot: &BootIdentity, deployment: &Deployment, cache: &CachedUpdate) -> Option<NativeCachedHint> {
        // Upstream validates and exposes update-sha256 against the booted
        // deployment's checksum. Never substitute the new commit's checksum.
        // A changed base ref is evidence of a previous candidate, not of
        // version ordering, freshness, download, signature or installability.
        if !booted_matches(boot, deployment) || !cache.ref_has_new_commit
            || cache.update_sha256 != boot.checksum
            || cache.osname != deployment.osname || cache.origin != deployment.origin
            || !checksum(&cache.checksum) || cache.checksum == deployment.checksum
            || !valid_version(&cache.version) || cache.version == deployment.version
        { return None; }
        Some(NativeCachedHint { version: cache.version.clone() })
    }

    fn os_path(path: &str) -> bool {
        let Some(suffix) = path.strip_prefix("/org/projectatomic/rpmostree1/") else { return false; };
        path.len() <= 255 && !suffix.is_empty() && suffix != "Sysroot"
            && suffix.split('/').all(|part| !part.is_empty() &&
                part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    }

    /// The only operations in this protocol are owner identity and three
    /// named properties. A fake bus can exercise the same complete sequence.
    pub(super) trait ReadBus {
        async fn owner(&mut self) -> Option<Owner>;
        async fn booted_path(&mut self, owner: &Owner) -> Option<String>;
        async fn deployment(&mut self, owner: &Owner, path: &str) -> Option<Deployment>;
        async fn cached(&mut self, owner: &Owner, path: &str) -> Option<CachedUpdate>;
    }

    pub(super) async fn read(bus: &mut impl ReadBus, boot: &BootIdentity) -> Option<NativeCachedHint> {
        let owner = bus.owner().await?;
        if !owner.valid() { return None; }
        let path = bus.booted_path(&owner).await?;
        if !os_path(&path) { return None; }
        let deployment = bus.deployment(&owner, &path).await?;
        if !booted_matches(boot, &deployment) { return None; }
        let cache = bus.cached(&owner, &path).await?;
        let projected = hint(boot, &deployment, &cache)?;
        // The unique owner, booted object and both relevant property
        // snapshots must still agree, including candidate origin and base.
        if bus.deployment(&owner, &path).await? != deployment
            || bus.cached(&owner, &path).await? != cache
            || bus.booted_path(&owner).await? != path
            || bus.owner().await? != owner
        { return None; }
        Some(projected)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::VecDeque;

        const OS: &str = "/org/projectatomic/rpmostree1/OS_fixture";

        struct FakeBus {
            owners: VecDeque<Option<Owner>>,
            paths: VecDeque<Option<String>>,
            deployments: VecDeque<Option<Deployment>>,
            caches: VecDeque<Option<CachedUpdate>>,
            trace: Vec<&'static str>,
        }

        impl ReadBus for FakeBus {
            async fn owner(&mut self) -> Option<Owner> {
                self.trace.push("owner");
                self.owners.pop_front().flatten()
            }
            async fn booted_path(&mut self, owner: &Owner) -> Option<String> {
                assert_eq!(owner.unique, ":1.23"); assert_eq!(owner.uid, 0);
                self.trace.push("Booted");
                self.paths.pop_front().flatten()
            }
            async fn deployment(&mut self, owner: &Owner, path: &str) -> Option<Deployment> {
                assert_eq!(owner.unique, ":1.23"); assert_eq!(path, OS);
                self.trace.push("BootedDeployment");
                self.deployments.pop_front().flatten()
            }
            async fn cached(&mut self, owner: &Owner, path: &str) -> Option<CachedUpdate> {
                assert_eq!(owner.unique, ":1.23"); assert_eq!(path, OS);
                self.trace.push("CachedUpdate");
                self.caches.pop_front().flatten()
            }
        }

        fn fixture() -> (BootIdentity, FakeBus) {
            let boot = BootIdentity::new("11111111-2222-3333-4444-555555555555", "fixture", &"a".repeat(64)).unwrap();
            let owner = Owner { bus_id: "1".repeat(32), unique: ":1.23".into(), uid: 0 };
            let deployment = Deployment {
                booted: true, osname: boot.osname.clone(), checksum: boot.checksum.clone(),
                version: "42.1".into(), origin: "fixture:stable".into(),
            };
            let cache = CachedUpdate {
                update_sha256: boot.checksum.clone(), osname: boot.osname.clone(),
                checksum: "b".repeat(64), version: "42.2".into(), origin: deployment.origin.clone(),
                ref_has_new_commit: true,
            };
            (boot, FakeBus {
                owners: [Some(owner.clone()), Some(owner)].into(),
                paths: [Some(OS.to_owned()), Some(OS.to_owned())].into(),
                deployments: [Some(deployment.clone()), Some(deployment)].into(),
                caches: [Some(cache.clone()), Some(cache)].into(),
                trace: vec![],
            })
        }

        fn run(bus: &mut FakeBus, identity: &BootIdentity) -> Option<NativeCachedHint> {
            tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(read(bus, identity))
        }

        #[test]
        fn w52_native_os_previous_cache_requires_the_current_boot_and_live_owner() {
            let (identity, mut bus) = fixture();
            assert_eq!(run(&mut bus, &identity), Some(NativeCachedHint { version: "42.2".into() }));
            assert_eq!(bus.trace, ["owner", "Booted", "BootedDeployment", "CachedUpdate",
                "BootedDeployment", "CachedUpdate", "Booted", "owner"]);
            let (identity, mut bus) = fixture();
            bus.owners[0] = None;
            assert_eq!(run(&mut bus, &identity), None);
            assert_eq!(bus.trace, ["owner"]);
            let (identity, mut bus) = fixture();
            bus.owners[0].as_mut().unwrap().uid = 1000;
            assert_eq!(run(&mut bus, &identity), None);
            assert_eq!(bus.trace, ["owner"]);
            let (identity, mut bus) = fixture();
            bus.owners[1].as_mut().unwrap().unique = ":1.99".into();
            assert_eq!(run(&mut bus, &identity), None);
            let (identity, mut bus) = fixture();
            bus.paths[0] = Some("/".into());
            assert_eq!(run(&mut bus, &identity), None);
            assert_eq!(bus.trace, ["owner", "Booted"]);
            let (identity, mut bus) = fixture();
            bus.paths[1] = Some("/org/projectatomic/rpmostree1/OS_other".into());
            assert_eq!(run(&mut bus, &identity), None);
        }

        #[test]
        fn w52_native_os_previous_cache_is_not_a_fresh_observation_after_thaw_or_timeout() {
            use super::super::within_observation_window;
            use std::time::{Duration, Instant};
            let t = Instant::now();
            let limit = Duration::from_millis(1500);
            assert!(within_observation_window(t, t + limit - Duration::from_millis(1), limit, 4, 4));
            assert!(!within_observation_window(t, t + limit, limit, 4, 4));
            assert!(!within_observation_window(t, t, limit, 4, 5));
            assert!(!within_observation_window(t + limit, t, limit, 4, 4));
        }

        #[test]
        fn w53_native_os_cache_drops_stale_long_version_on_bus_loss_and_reboot() {
            let long_version = format!("42.2-{}", "x".repeat(59));
            let (identity, mut current) = fixture();
            for cache in current.caches.iter_mut().flatten() {
                cache.version = long_version.clone();
            }
            assert_eq!(
                run(&mut current, &identity),
                Some(NativeCachedHint { version: long_version.clone() }),
            );

            // A prior read must not survive a failed current owner recheck.
            let (_, mut offline) = fixture();
            for cache in offline.caches.iter_mut().flatten() {
                cache.version = long_version.clone();
            }
            offline.owners[1] = None;
            assert_eq!(run(&mut offline, &identity), None);
            assert_eq!(offline.trace.last(), Some(&"owner"));

            // A bus restart can recycle the same unique name and object path.
            let (_, mut replaced_bus) = fixture();
            replaced_bus.owners[1].as_mut().unwrap().bus_id = "2".repeat(32);
            assert_eq!(run(&mut replaced_bus, &identity), None);
            assert_eq!(replaced_bus.trace.last(), Some(&"owner"));

            let rebooted = BootIdentity::new(
                "99999999-2222-3333-4444-555555555555",
                &identity.osname,
                &"b".repeat(64),
            ).unwrap();
            let booted_fixture = || {
                let (_, mut bus) = fixture();
                for deployment in bus.deployments.iter_mut().flatten() {
                    deployment.checksum = rebooted.checksum.clone();
                    deployment.version = long_version.clone();
                }
                bus
            };

            // After booting the previously cached version, a cache from the
            // prior deployment is neither a new version nor a current hint.
            let mut stale = booted_fixture();
            for cache in stale.caches.iter_mut().flatten() {
                cache.version = long_version.clone();
            }
            assert_eq!(run(&mut stale, &rebooted), None);
            assert_eq!(stale.trace, ["owner", "Booted", "BootedDeployment", "CachedUpdate"]);

            let next_version = format!("42.3-{}", "y".repeat(59));
            // Isolate the old base as the only bad field, even when the
            // stale cache advertises a different, plausible next version.
            let mut old_base = booted_fixture();
            for cache in old_base.caches.iter_mut().flatten() {
                cache.checksum = "c".repeat(64);
                cache.version = next_version.clone();
            }
            assert_eq!(run(&mut old_base, &rebooted), None);
            let mut refreshed = booted_fixture();
            for cache in refreshed.caches.iter_mut().flatten() {
                cache.update_sha256 = rebooted.checksum.clone();
                cache.checksum = "c".repeat(64);
                cache.version = next_version.clone();
            }
            assert_eq!(
                run(&mut refreshed, &rebooted),
                Some(NativeCachedHint { version: next_version }),
            );
        }

        #[test]
        fn w52_native_os_previous_cache_never_confuses_base_commit_version_or_origin() {
            for case in 0..13 {
                let (identity, mut bus) = fixture();
                match case {
                    0 => bus.deployments[0].as_mut().unwrap().booted = false,
                    1 => bus.deployments[0].as_mut().unwrap().checksum = "c".repeat(64),
                    2 => bus.deployments[0].as_mut().unwrap().osname = "foreign".into(),
                    3 => bus.caches[0].as_mut().unwrap().update_sha256 = "b".repeat(64),
                    4 => bus.caches[0].as_mut().unwrap().origin = "fixture:other".into(),
                    5 => bus.caches[0].as_mut().unwrap().checksum = "a".repeat(64),
                    6 => bus.caches[0].as_mut().unwrap().version = "42.1".into(),
                    7 => bus.caches[0].as_mut().unwrap().ref_has_new_commit = false,
                    8 => bus.caches[0].as_mut().unwrap().version = "".into(),
                    9 => bus.caches[0] = None,
                    10 => bus.caches[1].as_mut().unwrap().version = "42.3".into(),
                    11 => bus.deployments[1].as_mut().unwrap().origin = "fixture:other".into(),
                    12 => bus.caches[0].as_mut().unwrap().osname = "foreign".into(),
                    _ => unreachable!(),
                }
                assert_eq!(run(&mut bus, &identity), None, "case {case}");
            }
            assert!(BootIdentity::new("not-a-boot-id", "fixture", &"a".repeat(64)).is_none());
            assert!(BootIdentity::new("11111111-2222-3333-4444-555555555555", "../fixture", &"a".repeat(64)).is_none());
        }
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
pub(super) use proof::BootIdentity;
#[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
mod linux {
    use super::proof::{self, BootIdentity, CachedUpdate, Deployment, Owner, ReadBus};
    use super::{NativeCachedHint, within_observation_window};
    use serde::de::{self, MapAccess, Visitor};
    use std::{collections::BTreeMap, fmt, time::{Duration, Instant}};
    use zbus::{Connection, Proxy, connection::Builder as ConnectionBuilder,
        proxy::{CacheProperties, MethodFlags},
        zvariant::{DeserializeValue, DynamicDeserialize, OwnedObjectPath, OwnedValue, Signature, Type}};

    const DBUS: &str = "org.freedesktop.DBus";
    const DBUS_PATH: &str = "/org/freedesktop/DBus";
    const SOCKET: &str = "unix:path=/run/dbus/system_bus_socket";
    const SERVICE: &str = "org.projectatomic.rpmostree1";
    const SYSROOT_PATH: &str = "/org/projectatomic/rpmostree1/Sysroot";
    const SYSROOT: &str = "org.projectatomic.rpmostree1.Sysroot";
    const OS: &str = "org.projectatomic.rpmostree1.OS";
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
    const LIMIT: Duration = Duration::from_millis(1500);

    // Decode the a{sv} directly, before any map can silently replace a
    // duplicate key. Unknown keys are not consumed as evidence.
    struct Dict(BTreeMap<String, OwnedValue>);
    impl Type for Dict {
        const SIGNATURE: &'static Signature = <BTreeMap<String, OwnedValue> as Type>::SIGNATURE;
    }
    impl<'de> serde::Deserialize<'de> for Dict {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct DictVisitor;
            impl<'de> Visitor<'de> for DictVisitor {
                type Value = Dict;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("unambiguous bounded a{sv}")
                }
                fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Dict, M::Error> {
                    let mut entries = BTreeMap::new();
                    while let Some(key) = map.next_key::<String>()? {
                        if entries.len() >= 128 || key.len() > 128 || entries.contains_key(&key) {
                            return Err(de::Error::custom("ambiguous or oversized property"));
                        }
                        entries.insert(key, map.next_value::<OwnedValue>()?);
                    }
                    Ok(Dict(entries))
                }
            }
            d.deserialize_map(DictVisitor)
        }
    }
    struct VariantDict(Dict);
    impl Type for VariantDict {
        const SIGNATURE: &'static Signature = &Signature::Variant;
    }
    impl<'de> serde::Deserialize<'de> for VariantDict {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            let v: DeserializeValue<'de, Dict> = serde::Deserialize::deserialize(d)?;
            Ok(Self(v.0))
        }
    }
    impl Dict {
        fn text(&self, name: &str) -> Option<String> {
            let s = <&str>::try_from(self.0.get(name)?).ok()?;
            (s.len() <= 1024).then(|| s.to_owned())
        }
        fn flag(&self, name: &str) -> Option<bool> {
            bool::try_from(self.0.get(name)?).ok()
        }
        fn deployment(&self) -> Option<Deployment> {
            Some(Deployment {
                booted: self.flag("booted")?, osname: self.text("osname")?,
                checksum: self.text("checksum")?, version: self.text("version")?, origin: self.text("origin")?,
            })
        }
        fn cached(&self) -> Option<CachedUpdate> {
            Some(CachedUpdate {
                update_sha256: self.text("update-sha256")?, osname: self.text("osname")?,
                checksum: self.text("checksum")?, version: self.text("version")?, origin: self.text("origin")?,
                ref_has_new_commit: self.flag("ref-has-new-commit")?,
            })
        }
    }

    struct LinuxBus { conn: Connection }
    impl LinuxBus {
        async fn proxy<'a>(&'a self, destination: &'a str, path: &'a str, interface: &'a str) -> Option<Proxy<'a>> {
            zbus::proxy::Builder::<Proxy>::new(&self.conn)
                .destination(destination).ok()?.path(path).ok()?.interface(interface).ok()?
                .cache_properties(CacheProperties::No).build().await.ok()
        }

        async fn property<T>(&self, owner: &Owner, path: &str, interface: &str, name: &str) -> Option<T>
        where T: for<'d> DynamicDeserialize<'d> {
            // Every property call addresses the proven unique owner, not
            // the activatable well-known service. Never GetAll, Refresh,
            // CheckForUpdate, a CLI, or a method that modifies deployment.
            let proxy = self.proxy(&owner.unique, path, PROPERTIES).await?;
            proxy.call_with_flags("Get", MethodFlags::NoAutoStart.into(), &(interface, name))
                .await.ok()?
        }
    }

    impl ReadBus for LinuxBus {
        async fn owner(&mut self) -> Option<Owner> {
            let dbus = self.proxy(DBUS, DBUS_PATH, DBUS).await?;
            let bus_id: String = dbus.call_with_flags("GetId", MethodFlags::NoAutoStart.into(), &()).await.ok()??;
            let unique: String = dbus.call_with_flags("GetNameOwner", MethodFlags::NoAutoStart.into(), &(SERVICE,)).await.ok()??;
            // This query goes to the bus daemon, not to rpm-ostree.
            if !unique.starts_with(':') { return None; }
            let uid: u32 = dbus.call_with_flags("GetConnectionUnixUser", MethodFlags::NoAutoStart.into(),
                &(unique.as_str(),)).await.ok()??;
            Some(Owner { bus_id, unique, uid })
        }
        async fn booted_path(&mut self, owner: &Owner) -> Option<String> {
            let value: OwnedValue = self.property(owner, SYSROOT_PATH, SYSROOT, "Booted").await?;
            let path = OwnedObjectPath::try_from(value).ok()?;
            Some(path.as_str().to_owned())
        }
        async fn deployment(&mut self, owner: &Owner, path: &str) -> Option<Deployment> {
            let value: VariantDict = self.property(owner, path, OS, "BootedDeployment").await?;
            value.0.deployment()
        }
        async fn cached(&mut self, owner: &Owner, path: &str) -> Option<CachedUpdate> {
            let value: VariantDict = self.property(owner, path, OS, "CachedUpdate").await?;
            value.0.cached()
        }
    }

    /// Called only by the existing bounded background OS worker. The address
    /// is not taken from process environment or a user supplied override.
    pub(in super::super) fn inspect(boot: &BootIdentity) -> Option<NativeCachedHint> {
        use crate::odin_resume::recovery::global_wake_epoch;
        let wake = global_wake_epoch();
        let started = Instant::now();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        let read = rt.block_on(async {
            tokio::time::timeout(LIMIT, async {
                let conn = ConnectionBuilder::address(SOCKET).ok()?
                    .auth_mechanism(zbus::AuthMechanism::External).build().await.ok()?;
                proof::read(&mut LinuxBus { conn }, boot).await
            }).await.ok()?
        });
        // A late reply is not a fresh even-if-previous cache hint. Never
        // publish an observation collected before the current resume epoch.
        within_observation_window(started, Instant::now(), LIMIT, wake, global_wake_epoch())
            .then_some(read).flatten()
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
pub(super) use linux::inspect;
