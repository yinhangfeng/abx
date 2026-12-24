//! `node:` 命名空间的 source uid 边界。

use abx_core::wrapper::{NodeNamespace, is_valid_source_uid};

#[test]
fn source_uid_rejects_reserved_and_unsafe_values() {
    assert!(is_valid_source_uid("u-source"));
    assert!(is_valid_source_uid("Source_1.2"));
    assert!(is_valid_source_uid(&"a".repeat(64)));

    assert!(!is_valid_source_uid(""));
    assert!(!is_valid_source_uid("default"));
    assert!(!is_valid_source_uid(".hidden"));
    assert!(!is_valid_source_uid("-flag"));
    assert!(!is_valid_source_uid("a/b"));
    assert!(!is_valid_source_uid("a b"));
    assert!(!is_valid_source_uid("a=b"));
    assert!(!is_valid_source_uid("a@b"));
    assert!(!is_valid_source_uid(&"a".repeat(65)));
}

#[test]
fn node_namespace_trims_and_rejects_bad_prefix_or_uid() {
    assert_eq!(NodeNamespace::parse_uid(" node:u-source ").unwrap(), "u-source");
    assert_eq!(NodeNamespace::parse_uid("node:Source_1").unwrap(), "Source_1");
    assert!(NodeNamespace::parse_uid("u-source").is_err());
    assert!(NodeNamespace::parse_uid("node:default").is_err());
    assert!(NodeNamespace::parse_uid("node:").is_err());
    assert!(NodeNamespace::parse_uid("node:../escape").is_err());
}
