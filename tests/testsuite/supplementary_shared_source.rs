//! Supplement a registry while preserving primary package identities.

use cargo_test_support::registry::{self, Package, RegistryBuilder, TestRegistry};
use cargo_test_support::{Project, git, project, str};

use crate::prelude::*;

fn catalog(data: &str) {
    let path = registry::alt_registry_path();
    std::fs::write(path.join("catalog.json"), data).unwrap();
    let repo = git2::Repository::open(path).unwrap();
    git::add(&repo);
    git::commit(&repo);
}

fn setup(names: &str) -> (TestRegistry, Project) {
    registry::init();
    let security = RegistryBuilder::new().alternative().build();
    catalog(names);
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
        .file(
            ".cargo/config.toml",
            &format!(
                r#"
            [source.crates-io]
            patches = "security"

            [source.security]
            registry = "{}"
        "#,
                security.index_url()
            ),
        )
        .build();
    (security, p)
}

#[cargo_test]
fn separate_registry_does_not_participate_by_default() {
    let (_security, p) = setup(r#"["foo"]"#);
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.4-fix.1")
        .alternative(true)
        .publish();
    p.cargo("tree")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}
