//! Opt into an overlay registry advertised in the primary index.

use cargo_test_support::registry::{self, Package, RegistryBuilder, TestRegistry};
use cargo_test_support::{Execs, Project, project, str};

use crate::prelude::*;

const PROVIDER: &str = "https://security.invalid/index.git";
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
        &cargo_test_support::paths::cargo_home().join("config.toml"),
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

"#]])
            .run();
        assert_upstream(&p);
    }
}

#[cargo_test]
fn auto_selection_and_cached_replay() {
    let (_primary, p) = setup();
    cargo(&p, "update").run();
    assert_upstream(&p);
}

#[cargo_test]
fn invalid_advertised_url_is_checked_only_after_opt_in() {
    let (_primary, p) = setup();
    advertise(Some("invalid"));
    p.cargo("check").run();
    p.change_file(".cargo/config.toml", "");
    cargo(&p, "update").run();
}

#[cargo_test]
fn explicit_provider_wins_over_self_reference() {
    let (primary, p) = setup();
    advertise(Some(primary.index_url().as_str()));
    p.cargo("generate-lockfile").run();
    cargo(&p, "update foo --precise 1.2.3").run();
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
    cargo(&p, install).run();
    let bin = cargo_test_support::paths::cargo_home()
        .join("bin")
        .join(cargo_test_support::install::exe("consumer"));
    p.process(bin).with_stdout_data("primary\n").run();
}
