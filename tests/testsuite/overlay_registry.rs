//! Resolve overlays from a separate registry and preserve provider identity.

use cargo_test_support::registry::{self, Package};
use cargo_test_support::{Project, project, str};

use crate::prelude::*;

fn setup() -> Project {
    let security = registry::alt_init();
    project()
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
        .file(
            ".cargo/config.toml",
            &format!(
                r#"
            [source.crates-io]
            overlay-with = "security"

            [source.security]
            registry = "{}"
        "#,
                security.index_url()
            ),
        )
        .build()
}

#[cargo_test]
fn local_tag_with_an_overlay_registry() {
    let p = setup();
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-0.debian.2").publish();
    for version in ["1.2.4-0.debian.1", "1.2.4-0.ubuntu.1"] {
        Package::new("foo", version).alternative(true).publish();
    }
    p.cargo("tree -Zoverlay-registry -Zoverlay-tag -Zoverlay-convention")
        .masquerade_as_nightly_cargo(&["overlay-registry", "overlay-tag", "overlay-convention"])
        .arg("--config")
        .arg("source.crates-io.overlay-tag='debian'")
        .arg("--config")
        .arg("registries.dummy-registry.overlay-tag='debian'")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.4-0.debian.2

"#]])
        .run();
}
