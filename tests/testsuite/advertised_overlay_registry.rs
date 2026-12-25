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
fn advertised_registry_with_a_local_tag() {
    let (_primary, p) = setup();
    Package::new("foo", "1.2.4-0.fix.2").publish();
    Package::new("foo", "1.2.4-0.ubuntu.1")
        .alternative(true)
        .publish();
    let update = || {
        cargo(
            &p,
            "update -Zoverlay-tag -Zadvertised-overlay-tag -Zoverlay-convention",
        )
        .arg("--config")
        .arg("registries.crates-io.overlay-tag='fix'")
        .arg("--config")
        .arg("registries.dummy-registry.overlay-tag='fix'")
        .run();
    };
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
