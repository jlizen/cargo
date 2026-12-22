//! Supplement a registry without replacing its package identities.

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
    let (_security, p) = setup("{}");
    Package::new("foo", "1.2.3").publish();
    Package::new("foo", "1.2.3+ubuntu.1").archive_release();
    catalog(r#"{"foo":{"1.2.3":"1.2.3+ubuntu.1"}}"#);
    p.cargo("tree")
        .with_stdout_data(str![[r#"
consumer v0.0.0 ([ROOT]/foo)
└── foo v1.2.3

"#]])
        .run();
}

#[cargo_test]
fn directory_with_one_distribution_revision() {
    let (_security, p) = setup("{}");
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        replace-with = "debian"
        [source.debian]
        directory = "vendor"
    "#,
    );
    p.change_file(
        "vendor/foo/Cargo.toml",
        &cargo_test_support::basic_manifest("foo", "1.2.3+debian.1"),
    );
    p.change_file("vendor/foo/src/lib.rs", "");
    p.change_file("vendor/foo/.cargo-checksum.json", r#"{"files":{}}"#);
    p.cargo("check --offline").run();
    assert!(p.read_lockfile().contains("1.2.3+debian.1"));
}

#[cargo_test]
fn local_registry_with_an_exact_pin() {
    let (_security, p) = setup("{}");
    p.change_file(
        ".cargo/config.toml",
        r#"
        [source.crates-io]
        replace-with = "ubuntu"
        [source.ubuntu]
        local-registry = "../registry"
    "#,
    );
    p.change_file(
        "Cargo.toml",
        &p.read_file("Cargo.toml").replace("1.2.3", "=1.2.3"),
    );
    Package::new("foo", "1.2.3+debian.1.ubuntu.2")
        .local(true)
        .publish();
    p.cargo("check --offline").run();
    assert!(p.read_lockfile().contains("1.2.3+debian.1.ubuntu.2"));
}
