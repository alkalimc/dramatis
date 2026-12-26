//! Endpoint edits run entirely against injected credentials and a temporary home.

use super::*;
use api::endpoints::Model;
use api::port::PROXY_ACCOUNT;
use std::fs;

fn invalid(field: &str) -> ApiError {
    ApiError::Invalid {
        field: field.into(),
    }
}

#[tokio::test]
async fn the_proxy_account_is_reserved_for_network_settings() {
    let r = rig();
    let e = &r.engine;
    e.set_network(
        manual("https://proxy.example.invalid:9999"),
        Some("proxy".into()),
    )
    .await
    .unwrap();
    assert!(e.network().await.unwrap().has_password);
    e.add_profile(profile("real")).await.unwrap();
    for name in [PROXY_ACCOUNT, " (PrOxY) ", "bad\nname"] {
        let bad = profile(name);
        assert_eq!(e.add_profile(bad.clone()).await, Err(invalid("name")));
        assert_eq!(
            e.update_profile("real".into(), bad.clone()).await,
            Err(invalid("name"))
        );
        assert_eq!(
            e.update_profile(name.into(), profile("other")).await,
            Err(invalid("name"))
        );
        assert_eq!(e.remove_profile(name.into()).await, Err(invalid("name")));
        assert_eq!(
            e.set_key(name.into(), "model".into()).await,
            Err(invalid("name"))
        );
        assert_eq!(
            e.models_for_setup(&bad, "typed").await,
            Err(invalid("name"))
        );
        assert_eq!(e.fetch_models(name.into()).await, Err(invalid("name")));
        assert_eq!(
            e.test_endpoint(name.into(), "m".into()).await,
            Err(invalid("name"))
        );
        assert_eq!(
            e.setup_endpoint(EndpointSetup {
                name: name.into(),
                ..setup("m")
            })
            .await,
            Err(invalid("name"))
        );
    }
    assert_eq!(e.current_endpoints().profiles, [profile("real")]);
    assert!(!e.ports.keys.has("real") && !e.ports.keys.has("other"));
    assert!(e.ports.keys.has(PROXY_ACCOUNT));
    e.set_network(NetworkSetting::default(), Some(String::new()))
        .await
        .unwrap();
    assert!(!e.network().await.unwrap().has_password);
}

#[tokio::test]
async fn invalid_or_unclaimed_profiles_cannot_adopt_a_key() {
    let r = rig();
    let e = &r.engine;
    e.ports.keys.set("mine", "orphan").unwrap();
    assert_eq!(e.add_profile(profile("mine")).await, Err(invalid("name")));
    assert_eq!(e.setup_endpoint(setup("m")).await, Err(invalid("name")));
    assert!(!e.home.endpoints().exists());
    e.add_profile(profile("a")).await.unwrap();
    e.set_key("a".into(), "active".into()).await.unwrap();
    assert_eq!(
        e.update_profile("a".into(), profile("mine")).await,
        Err(invalid("name"))
    );
    let duplicate = Model {
        id: "m".into(),
        ..Default::default()
    };
    let mut bad = profile("b");
    bad.models = vec![duplicate.clone(), duplicate];
    assert_eq!(
        e.update_profile("a".into(), bad.clone()).await,
        Err(invalid("model"))
    );
    assert_eq!(e.models_for_setup(&bad, "").await, Err(invalid("model")));
    bad.base_url = "https://user:pass@example.invalid/api".into();
    assert_eq!(e.add_profile(bad).await, Err(invalid("base_url")));
    assert_eq!(e.current_endpoints().profiles, [profile("a")]);
    assert!(e.ports.keys.has("a") && e.ports.keys.has("mine") && !e.ports.keys.has("b"));
}

#[tokio::test]
async fn gateway_paths_can_change_but_keys_never_move_between_servers() {
    let r = rig();
    let e = &r.engine;
    e.setup_endpoint(setup("m")).await.unwrap();
    let mut next = e.current_endpoints().profiles.remove(0);
    next.base_url = "https://API.example.invalid:443/gateway/v2?route=a".into();
    e.update_profile("mine".into(), next.clone()).await.unwrap();
    assert!(e.endpoints().await.unwrap().profiles[0].has_key);
    let before = fs::read(e.home.endpoints()).unwrap();
    for url in [
        "http://api.example.invalid",
        "https://api.example.invalid:444",
        "https://other.invalid",
    ] {
        next.base_url = url.into();
        assert_eq!(
            e.update_profile("mine".into(), next.clone()).await,
            Err(invalid("name"))
        );
        for key in [None, Some("replacement".into())] {
            assert_eq!(
                e.setup_endpoint(EndpointSetup {
                    base_url: url.into(),
                    key,
                    ..setup("m")
                })
                .await,
                Err(invalid("name"))
            );
        }
        assert_eq!(fs::read(e.home.endpoints()).unwrap(), before);
    }
    next.name = "other".into();
    e.update_profile("mine".into(), next).await.unwrap();
    let view = e.endpoints().await.unwrap();
    assert_eq!(view.roles.unwrap().chat.profile, "other");
    assert!(!view.profiles[0].has_key && !e.ports.keys.has("mine"));
    e.set_key("other".into(), "replacement".into())
        .await
        .unwrap();
    assert!(e.ports.keys.has("other") && !e.ports.keys.has("mine"));
}

#[derive(Default)]
struct LockedKeys {
    keys: MemoryKeys,
    refuse_probe: AtomicBool,
    refuse_write: AtomicBool,
}

impl LockedKeys {
    fn check(&self, flag: &AtomicBool) -> ApiResult<()> {
        if flag.load(Ordering::Relaxed) {
            return Err(ApiError::Keychain {
                detail: "locked".into(),
            });
        }
        Ok(())
    }
}

impl KeyStore for LockedKeys {
    fn exists(&self, profile: &str) -> ApiResult<bool> {
        self.check(&self.refuse_probe)?;
        self.keys.exists(profile)
    }

    fn set(&self, profile: &str, key: &str) -> ApiResult<()> {
        self.check(&self.refuse_write)?;
        self.keys.set(profile, key)
    }

    fn delete(&self, profile: &str) -> ApiResult<()> {
        self.check(&self.refuse_write)?;
        self.keys.delete(profile)
    }

    fn rename(&self, from: &str, to: &str) -> ApiResult<()> {
        self.check(&self.refuse_write)?;
        self.keys.rename(from, to)
    }
}

#[tokio::test]
async fn keychain_errors_restore_the_file_agent_and_credential_owner() {
    let mut r = rig();
    let keys = Arc::new(LockedKeys::default());
    r.engine.ports.keys = keys.clone();
    let e = &r.engine;
    let locked = Err(ApiError::Keychain {
        detail: "locked".into(),
    });
    keys.refuse_probe.store(true, Ordering::Relaxed);
    assert_eq!(e.add_profile(profile("a")).await, locked);
    keys.refuse_probe.store(false, Ordering::Relaxed);
    keys.refuse_write.store(true, Ordering::Relaxed);
    assert_eq!(e.setup_endpoint(setup("m")).await, locked);
    let path = e.home.endpoints();
    assert!(!path.exists());
    assert_eq!(e.current_endpoints(), Endpoints::default());
    assert_eq!(*r.spy.endpoints.lock().unwrap(), Endpoints::default());

    keys.refuse_write.store(false, Ordering::Relaxed);
    e.add_profile(profile("a")).await.unwrap();
    e.set_key("a".into(), "key".into()).await.unwrap();
    let original = format!("# my config\n{}", fs::read_to_string(&path).unwrap());
    fs::write(&path, &original).unwrap();
    let before = e.current_endpoints();
    keys.refuse_write.store(true, Ordering::Relaxed);
    assert_eq!(e.setup_endpoint(setup("m")).await, locked);
    assert_eq!(e.update_profile("a".into(), profile("b")).await, locked);
    let mut other = profile("b");
    other.base_url = "https://other.invalid/v1".into();
    assert_eq!(e.update_profile("a".into(), other).await, locked);
    assert_eq!(e.remove_profile("a".into()).await, locked);
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    assert_eq!(e.current_endpoints(), before);
    assert_eq!(*r.spy.endpoints.lock().unwrap(), before);
    assert!(keys.has("a") && !keys.has("b") && !keys.has("mine"));
}

#[tokio::test]
async fn failed_file_or_agent_updates_never_move_the_key() {
    let r = rig();
    let e = &r.engine;
    e.add_profile(profile("a")).await.unwrap();
    e.set_key("a".into(), "key".into()).await.unwrap();
    let path = e.home.endpoints();
    let before = fs::read(&path).unwrap();
    let tmp = path.with_extension(format!("toml.{}.part", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    assert!(matches!(
        e.setup_endpoint(setup("m")).await,
        Err(ApiError::Io { .. })
    ));
    assert!(matches!(
        e.update_profile("a".into(), profile("b")).await,
        Err(ApiError::Io { .. })
    ));
    fs::remove_dir(tmp).unwrap();
    r.spy.reject_endpoints.store(true, Ordering::Relaxed);
    assert_eq!(
        e.update_profile("a".into(), profile("b")).await,
        Err(ApiError::Busy)
    );
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(e.current_endpoints().profiles, [profile("a")]);
    assert!(e.ports.keys.has("a") && !e.ports.keys.has("b") && !e.ports.keys.has("mine"));
}

#[tokio::test]
async fn a_server_change_waits_for_readers_and_rejects_a_stale_writer() {
    let r = rig();
    let e = &r.engine;
    e.add_profile(profile("mine")).await.unwrap();
    let stale = Engine::open(e.home.clone(), None, e.ports.clone()).unwrap();
    let (reader, _) = e.saved_profile("mine").unwrap();
    assert_eq!(e.setup_endpoint(setup("m")).await, Err(ApiError::Busy));
    assert_eq!(stale.setup_endpoint(setup("m")).await, Err(ApiError::Busy));
    drop(reader);
    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(e.setup_endpoint(setup("m")).await, Err(ApiError::Busy));
    assert!(!e.ports.keys.has("mine"));
    r.spy.busy.store(false, Ordering::Relaxed);
    e.setup_endpoint(setup("m")).await.unwrap();
    assert!(e.ports.keys.has("mine"));
    assert_eq!(stale.fetch_models("mine".into()).await, Err(ApiError::Busy));
    assert_eq!(
        stale.set_key("mine".into(), "wrong".into()).await,
        Err(ApiError::Busy)
    );
}

#[tokio::test]
async fn a_background_binding_reserves_the_selected_account_until_the_key_is_bound() {
    let r = rig();
    let e = &r.engine;
    e.add_profile(profile("mine")).await.unwrap();
    let selected = super::super::endpoints::selection(
        &e.home.endpoints(),
        &e.current_endpoints(),
        &e.ports.keys,
    );
    let guard = selected.reserve().unwrap().unwrap();
    let writer = Engine::open(e.home.clone(), None, e.ports.clone()).unwrap();
    assert_eq!(writer.setup_endpoint(setup("m")).await, Err(ApiError::Busy));
    assert!(!e.ports.keys.has("mine"));
    drop(guard);
    writer.setup_endpoint(setup("m")).await.unwrap();
    assert!(matches!(selected.reserve(), Err(ApiError::Busy)));
}
