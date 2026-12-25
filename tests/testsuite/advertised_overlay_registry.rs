//! Opt into an overlay registry advertised in the primary index.

use cargo_test_support::registry::{self, Package, RegistryBuilder, TestRegistry};
use cargo_test_support::{Execs, Project, paths, project, str};

use crate::prelude::*;

const PROVIDER: &str = "https://security.invalid/index.git";
const MANUAL: &str = "[registries.crates-io]\noverlay = 'manual'";
const AUTO: &str = "[registries.crates-io]\noverlay = 'auto'";

fn advertise(url: Option<&str>) {
    let path = registry::registry_path().join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    if let Some(url) = url {
        config["overlay-with"] = url.into();
    } else {
        config.as_object_mut().unwrap().remove("overlay-with");
    }
    std::fs::write(path, config.to_string()).unwrap();
}

fn setup() -> (TestRegistry, Project) {
    let primary = RegistryBuilder::new().http_index().build();
    let _provider = RegistryBuilder::new().alternative().build();
    advertise(Some(PROVIDER));
    // Serve the advertised HTTPS index from the test's local Git registry.
    cargo_util::paths::append(
        &paths::cargo_home().join("config.toml"),
        format!("\n[source.security]\nregistry = '{PROVIDER}'\nreplace-with = 'alternative'\n")
            .as_bytes(),
    )
    .unwrap();
    Package::new("foo", "1.2.3")
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "primary";"#)
        .publish();
    Package::new("foo", "1.2.4-0.fix.1")
        .alternative(true)
        .file("src/lib.rs", r#"pub const ORIGIN: &str = "provider";"#)
        .publish();
    let p = project()
        .file(
            "Cargo.toml",
            r#"
            [package]
            name = "consumer"
            edition = "2021"

            [dependencies]
            foo = "1.2.3"
        "#,
        )
        .file("src/lib.rs", "")
        .file(".cargo/config.toml", AUTO)
        .build();
    (primary, p)
}

#[track_caller]
fn assert_upstream(p: &Project) {
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"

"#]],
    );
}

#[track_caller]
fn assert_overlay(p: &Project) {
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4-0.fix.1"
source = "registry+https://security.invalid/index.git"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"
...
"#]],
    );
}

#[cargo_test]
fn overlay_registry_alone_ignores_advertisements() {
    let (_primary, p) = setup();
    p.cargo("check").run();
    assert_upstream(&p);
    p.cargo("update -Zoverlay-registry")
        .masquerade_as_nightly_cargo(&["overlay-registry"])
        .run();
    assert_upstream(&p);
}

fn cargo(p: &Project, command: &str) -> Execs {
    let mut cmd = p.cargo(command);
    cmd.arg("-Zadvertised-overlay-registry")
        .masquerade_as_nightly_cargo(&["advertised-overlay-registry"]);
    cmd
}

#[cargo_test]
fn update_without_advertisement_flag_returns_to_upstream() {
    let (_primary, p) = setup();
    p.cargo("generate-lockfile").run();
    let upstream = p.read_lockfile();

    for command in ["update", "update -p foo"] {
        cargo(&p, "update").run();
        assert_overlay(&p);
        p.cargo(command).run();
        assert_eq!(p.read_lockfile(), upstream);
    }
}

#[cargo_test]
fn default_manual_mode_suggests_then_applies_the_requested_release() {
    let (_primary, p) = setup();
    p.change_file(".cargo/config.toml", "");
    for command in [
        "generate-lockfile -Zadvertised-overlay-registry",
        "generate-lockfile -Zadvertised-overlay-registry -Zoverlay-registry",
    ] {
        p.cargo(command)
            .masquerade_as_nightly_cargo(&["advertised-overlay-registry", "overlay-registry"])
            .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[UPDATING] `alternative` index
[NOTE] downstream release v1.2.4-0.fix.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zadvertised-overlay-registry` to apply downstream releases

"#]])
            .run();
        assert_upstream(&p);
    }
    cargo(&p, "update -p foo@1.2.3 --overlay-only").run();
    assert_overlay(&p);
    cargo(&p, "check --locked").run();
    cargo(&p, "tree --frozen").with_stderr_data("").run();
}

#[cargo_test]
fn default_manual_mode_accepts_an_explicit_overlay_requirement() {
    let (_primary, p) = setup();
    p.change_file(".cargo/config.toml", "");
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.4-0.fix.1"),
    );
    cargo(&p, "check").run();
    assert_overlay(&p);
    cargo(&p, "check --locked").run();
}

#[cargo_test]
fn manual_update_keeps_the_adopted_revision() {
    let (_primary, p) = setup();
    p.change_file(".cargo/config.toml", MANUAL);
    p.cargo("generate-lockfile").run();
    cargo(&p, "update -p foo --precise 1.2.4-0.fix.1").run();
    assert_overlay(&p);

    Package::new("foo", "1.2.4-0.fix.2")
        .alternative(true)
        .publish();
    cargo(&p, "update")
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[UPDATING] `alternative` index
[LOCKING] 0 packages to highest compatible versions
[NOTE] downstream release v1.2.4-0.fix.2 available for foo v1.2.4-0.fix.1 (registry `https://security.invalid/index.git`)
[HELP] run `cargo update -p foo@1.2.4-0.fix.1 --overlay-only -Zadvertised-overlay-registry` to apply downstream releases

"#]])
        .run();
    assert_overlay(&p);
    cargo(&p, "update -p foo").run();
    assert_overlay(&p);
    Package::new("foo", "1.2.4").publish();
    cargo(&p, "update").run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"
...
"#]],
    );
}

fn locked_overlay() -> (TestRegistry, Project) {
    let (primary, p) = setup();
    cargo(&p, "check").run();
    assert_overlay(&p);
    (primary, p)
}

fn locked_overlay_error() -> impl snapbox::IntoData {
    str![[r#"
...
[..]locked overlay [..] requires `-Zoverlay-registry` or `-Zadvertised-overlay-registry` and a matching `overlay-with` [..]
...
"#]]
}

#[cargo_test]
fn auto_selection_and_cached_replay() {
    let (_primary, p) = locked_overlay();
    let lock = p.read_lockfile();

    advertise(None);
    cargo(&p, "check --frozen").run();
    cargo(&p, "check --locked").run();
    assert_eq!(p.read_lockfile(), lock);
    for next in [Some("https://other.invalid/index.git"), None] {
        advertise(next);
        // Refresh the primary index independently of the locked overlay.
        p.cargo("generate-lockfile").run();
        p.change_file("Cargo.lock", &lock);
        for command in ["check --locked", "update --overlay-only"] {
            cargo(&p, command)
                .with_status(101)
                .with_stderr_data(locked_overlay_error())
                .run();
            assert_eq!(p.read_lockfile(), lock);
        }
    }
    p.change_file(".cargo/config.toml", "");
    cargo(&p, "update foo").run();
    assert_upstream(&p);
}

#[cargo_test]
fn locked_overlay_requires_a_cached_advertisement_offline() {
    let (_primary, p) = locked_overlay();
    let lock = p.read_lockfile();

    // Keep both crates and their index entries cached.
    let config = paths::cargo_home().join("registry/index/*/config.json");
    let cached = p.glob(config).next().unwrap().unwrap();
    std::fs::remove_file(cached).unwrap();
    cargo(&p, "check --frozen")
        .with_status(101)
        .with_stderr_data(str![[r#"
[ERROR] failed to get `foo` as a dependency of package `consumer v0.0.0 ([ROOT]/foo)`

Caused by:
  config.json not found

"#]])
        .run();
    assert_eq!(p.read_lockfile(), lock);
    cargo(&p, "check --locked").run();
    cargo(&p, "check --frozen").run();
}

#[cargo_test]
fn local_override_must_match_the_locked_registry() {
    let (_primary, p) = locked_overlay();
    let lock = p.read_lockfile();

    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        overlay-with = "other"
        [source.other]
        registry = "https://other.invalid/index.git"
        "#,
    );
    cargo(&p, "check --locked")
        .with_status(101)
        .with_stderr_data(locked_overlay_error())
        .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn invalid_advertised_url_is_checked_only_after_opt_in() {
    let (_primary, p) = setup();
    advertise(Some("invalid"));
    p.cargo("check").run();
    p.change_file(".cargo/config.toml", "");
    cargo(&p, "update")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]invalid `overlay-with` index URL
...
"#]])
        .run();
}

#[cargo_test]
fn advertised_index_allows_a_username_but_rejects_a_password() {
    let (_primary, p) = setup();
    advertise(Some("https://reader:secret@security.invalid/index.git"));
    cargo(&p, "check")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]registry URLs may not contain passwords
...
"#]])
        .run();

    let index = "https://reader@security.invalid/index.git";
    advertise(Some(index));
    p.change_file(
        ".cargo/config.toml",
        &format!("{AUTO}\n[source.reader]\nregistry = '{index}'\nreplace-with = 'alternative'"),
    );
    cargo(&p, "update").run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
source = "registry+https://reader@security.invalid/index.git"
overlay-of = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );
}

#[cargo_test]
fn sparse_advertisement_requires_opt_in() {
    let (_primary, p) = setup();
    advertise(Some("sparse+https://security.invalid/"));
    p.change_file(".cargo/config.toml", "");
    p.cargo("check").run();
    cargo(&p, "update")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]`overlay-with` requires a Git registry index (mirrors may use a Git index, local-registry or directory)
...
"#]])
        .run();
}

#[cargo_test]
fn explicit_provider_wins_over_self_reference() {
    let (primary, p) = setup();
    advertise(Some(primary.index_url().as_str()));
    p.cargo("generate-lockfile").run();
    cargo(&p, "update foo --precise 1.2.3").run();
    cargo(&p, "update")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]expected a separate registry for `overlay-with`
...
"#]])
        .run();
    p.change_file(
        ".cargo/config.toml",
        &format!("{AUTO}\n[source.crates-io]\noverlay-with = 'security'"),
    );
    cargo(&p, "update")
        .arg("--config")
        .arg("source.crates-io.overlay='manual'")
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 0 packages to highest compatible versions
[UPDATING] `alternative` index
[NOTE] downstream release v1.2.4-0.fix.1 available for foo v1.2.3
[HELP] run `cargo update -p foo@1.2.3 --overlay-only -Zadvertised-overlay-registry` to apply downstream releases

"#]])
        .run();
    assert_upstream(&p);
    cargo(&p, "update").run();
    assert_overlay(&p);
    cargo(&p, "check --locked")
        .arg("--config")
        .arg("source.crates-io.overlay='manual'")
        .run();
}

#[cargo_test]
fn published_install_requires_opt_in() {
    let (_primary, p) = setup();
    cargo(&p, "generate-lockfile").run();
    Package::new("consumer", "0.0.0")
        .dep("foo", "1.2.3")
        .file("Cargo.lock", &p.read_lockfile())
        .file(
            "src/main.rs",
            r#"fn main() { println!("{}", foo::ORIGIN); }"#,
        )
        .publish();
    let install = "install consumer --debug --locked";
    p.cargo(install)
        .with_status(101)
        .with_stderr_data(locked_overlay_error())
        .run();
    cargo(&p, install).run();
    let bin = paths::cargo_home()
        .join("bin")
        .join(cargo_test_support::install::exe("consumer"));
    p.process(bin).with_stdout_data("provider\n").run();
}

fn refresh_after_locked_lookup() -> (TestRegistry, Project) {
    let (primary, p) = setup();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml") + "\nstep = { path = 'step' }\n"),
    );
    let manifest = cargo_test_support::basic_manifest("step", "1.0.0");
    p.change_file("step/Cargo.toml", &manifest);
    p.change_file("step/src/lib.rs", "");
    cargo(&p, "check").run();
    assert_overlay(&p);

    // The locked foo query sees the cached advertisement. Querying bar
    // then forces a refresh of the primary index in the same resolution.
    Package::new("bar", "1.0.0").publish();
    Package::new("bar", "1.0.1-0.acme.1")
        .alternative(true)
        .publish();
    p.change_file(
        "step/Cargo.toml",
        &(manifest + "\n[dependencies]\nbar = '1'\n"),
    );
    (primary, p)
}

#[cargo_test]
fn refreshed_index_changes_overlay_registry() {
    let (_primary, p) = refresh_after_locked_lookup();
    let lock = p.read_lockfile();
    advertise(Some("https://other.invalid/index.git"));
    cargo(&p, "check")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]changed its overlay registry during resolution
...
"#]])
        .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn refreshed_index_stops_new_overlays_from_old_provider() {
    let (_primary, p) = refresh_after_locked_lookup();
    let lock = p.read_lockfile();
    advertise(None);
    cargo(&p, "check")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]stopped advertising its overlay provider during resolution
...
"#]])
        .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn precise_update_uses_the_advertised_provider() {
    let (_primary, p) = setup();
    p.cargo("generate-lockfile").run();
    let upstream = p.read_lockfile();
    Package::new("foo", "1.2.4").publish();

    cargo(&p, "update -p foo --precise 1.2.4-0.fix.1").run();
    assert_overlay(&p);
    cargo(&p, "check --locked").run();
    cargo(&p, "update -p foo --precise 1.2.3").run();
    assert_eq!(p.read_lockfile(), upstream);
}

#[cargo_test]
fn precise_primary_prerelease_with_or_without_an_advertisement() {
    let (_primary, p) = setup();
    p.cargo("generate-lockfile").run();
    let upstream = p.read_lockfile();
    let version = "1.2.4-0.acme.1";
    let checksum = Package::new("foo", version).publish();
    Package::new("foo", "1.2.4").publish();

    for provider in [None, Some(PROVIDER)] {
        advertise(provider);
        cargo(&p, &format!("update -p foo --precise {version}")).run();
        p.assert_file(
            "Cargo.lock",
            format!(
                r#"...
name = "foo"
version = "{version}"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
"#
            ),
        );
        cargo(&p, "check --locked").run();
        cargo(&p, "update -p foo --precise 1.2.3").run();
        assert_eq!(p.read_lockfile(), upstream);
    }
}

#[cargo_test]
fn missing_precise_release_without_an_advertisement_keeps_the_lockfile() {
    let (_primary, p) = setup();
    advertise(None);
    p.change_file(".cargo/config.toml", "");
    cargo(&p, "generate-lockfile")
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version

"#]])
        .run();
    let lock = p.read_lockfile();
    Package::new("foo", "1.2.4").publish();

    cargo(&p, "update -p foo --precise 1.2.4-0.fix.1")
        .with_status(101)
        .with_stderr_data(str![[r#"
...
[..]no matching release for `foo@1.2.4-0.fix.1`
...
"#]])
        .run();
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn overlay_only_uses_the_advertised_registry_for_an_exact_pin() {
    let (_primary, p) = setup();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    p.cargo("generate-lockfile").run();
    assert_upstream(&p);
    cargo(&p, "update --overlay-only").run();
    assert_overlay(&p);
    cargo(&p, "check --locked").run();
}

#[cargo_test]
fn packaging_skips_the_advertised_registry() {
    let (_primary, p) = setup();
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml")
            .replace("[package]", "[package]\nversion = '1.0.0'"),
    );
    cargo(&p, "generate-lockfile").run();
    assert_overlay(&p);
    let lock = p.read_lockfile();
    cargo(&p, "package --no-verify").run();
    let name = "consumer-1.0.0.crate";
    let archive = std::fs::File::open(p.root().join("target/package").join(name)).unwrap();
    cargo_test_support::publish::validate_crate_contents(
        archive,
        name,
        &["Cargo.lock", "Cargo.toml", "Cargo.toml.orig", "src/lib.rs"],
        [(
            "Cargo.lock",
            str![[r#"
...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"
...
"#]],
        )],
    );
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn advertised_registry_in_manual_mode_takes_precedence_over_local_tag() {
    let (_primary, p) = setup();
    p.change_file(".cargo/config.toml", "");
    Package::new("foo", "1.2.4-0.fix.2").publish();
    let tagged = |command: &str| {
        cargo(&p, command)
            .arg("-Zoverlay-tag")
            .arg("--config")
            .arg("registries.crates-io.overlay-tag='fix'")
            .arg("--config")
            .arg("registries.dummy-registry.overlay-tag='fix'")
            .run();
    };
    tagged("generate-lockfile");
    assert_upstream(&p);
    tagged("update --overlay-only");
    assert_overlay(&p);
}

#[cargo_test]
fn unmatched_registry_tag_does_not_fall_through_to_same_source_overlays() {
    let (_primary, p) = setup();
    Package::new("foo", "1.2.4-0.mypatch.1").publish();
    for registry in ["", "overlay-with = 'security'"] {
        p.change_file(
            ".cargo/config.toml",
            &format!(
                "[source.crates-io]\n{registry}\noverlay-tag = 'mypatch'\n\
                 [registries.dummy-registry]\noverlay-tag = 'mypatch'\n{AUTO}"
            ),
        );
        cargo(&p, "generate-lockfile -Zoverlay-tag -Zoverlay-convention").run();
        assert_upstream(&p);
        cargo(
            &p,
            "update --overlay-only -Zoverlay-tag -Zoverlay-convention",
        )
        .run();
        assert_upstream(&p);
    }
}

#[cargo_test]
fn advertised_registry_with_a_local_tag() {
    let (_primary, p) = setup();
    Package::new("foo", "1.2.4-0.fix.2").publish();
    Package::new("foo", "1.2.4-0.ubuntu.1")
        .alternative(true)
        .publish();
    let update = || {
        cargo(
            &p,
            "update -Zoverlay-registry -Zoverlay-tag -Zadvertised-overlay-tag -Zoverlay-convention",
        )
        .arg("--config")
        .arg("registries.crates-io.overlay-tag='fix'")
        .arg("--config")
        .arg("registries.dummy-registry.overlay-tag='fix'")
        .run();
    };
    update();
    assert_overlay(&p);
    // When the primary stops advertising, selection returns to the local tag.
    advertise(None);
    update();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4-0.fix.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );
}

#[cargo_test]
fn package_keeps_only_the_same_source_overlay() {
    let (_primary, p) = setup();
    p.change_file(
        "Cargo.toml",
        &(p.read_file("Cargo.toml")
            .replace("[package]", "[package]\nversion = '1.0.0'")
            + "
bar = '1'
"),
    );
    // Lock a same-source overlay before opting into the advertised registry for foo.
    Package::new("bar", "1.0.0").publish();
    Package::new("bar", "1.0.1-0.local.1").publish();
    p.cargo("generate-lockfile -Zoverlay-tag")
        .masquerade_as_nightly_cargo(&["overlay-tag"])
        .arg("--config")
        .arg("registries.dummy-registry.overlay-tag='local'")
        .run();
    cargo(&p, "update -p foo -Zoverlay-tag").run();
    assert_overlay(&p);
    let lock = p.read_lockfile();

    cargo(&p, "package -Zoverlay-tag").run();
    let name = "consumer-1.0.0.crate";
    let archive = std::fs::File::open(p.root().join("target/package").join(name)).unwrap();
    cargo_test_support::publish::validate_crate_contents(
        archive,
        name,
        &["Cargo.lock", "Cargo.toml", "Cargo.toml.orig", "src/lib.rs"],
        [(
            "Cargo.lock",
            str![[r#"
...
name = "bar"
version = "1.0.1-0.local.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
...
name = "foo"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "[..]"
...
"#]],
        )],
    );
    assert_eq!(p.read_lockfile(), lock);
}

#[cargo_test]
fn precise_overlay_from_primary_when_no_registry_is_advertised() {
    let (_primary, p) = setup();
    advertise(None);
    p.cargo("generate-lockfile").run();
    Package::new("foo", "1.2.4-0.local.1").publish();
    cargo(
        &p,
        "update -p foo --precise 1.2.4-0.local.1 -Zoverlay-convention",
    )
    .run();
    p.assert_file(
        "Cargo.lock",
        str![[r#"
...
name = "foo"
version = "1.2.4-0.local.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
...
"#]],
    );
}
