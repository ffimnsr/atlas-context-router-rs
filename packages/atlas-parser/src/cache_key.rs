//! Per-language extractor cache keys.
//!
//! The whole-config parser fingerprint stays the fail-closed gate for external
//! grammar configuration. This key adds reuse granularity inside a build: a
//! file can skip re-extraction only when its language, extractor revision, and
//! grammar ABI version are unchanged.

use crate::lang;

/// Cache key for a bundled language, or `None` when the language is external
/// (whole-config fingerprint already governs it).
pub fn language_cache_key(language: &str) -> Option<String> {
    let (revision, abi) = match language {
        "rust" => (
            lang::rust::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_rust::LANGUAGE).abi_version(),
        ),
        "go" => (
            lang::go::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_go::LANGUAGE).abi_version(),
        ),
        "python" => (
            lang::python::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_python::LANGUAGE).abi_version(),
        ),
        "javascript" | "typescript" | "tsx" => (
            lang::javascript::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_javascript::LANGUAGE).abi_version(),
        ),
        "markdown" => (
            lang::markdown::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_md::LANGUAGE).abi_version(),
        ),
        "json" => (
            lang::json::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_json::LANGUAGE).abi_version(),
        ),
        "toml" => (lang::toml::EXTRACTOR_REVISION, 0),
        "html" => (
            lang::html::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_html::LANGUAGE).abi_version(),
        ),
        "css" => (
            lang::css::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_css::LANGUAGE).abi_version(),
        ),
        "c" => (
            lang::c::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_c::LANGUAGE).abi_version(),
        ),
        "mcp_config" => (lang::mcp_config::EXTRACTOR_REVISION, 0),
        _ => return None,
    };
    Some(format!("{language}:r{revision}:a{abi}"))
}

/// Current revision for every bundled language, sorted by language name.
pub fn language_revisions() -> Vec<(&'static str, u32)> {
    vec![
        ("c", lang::c::EXTRACTOR_REVISION),
        ("css", lang::css::EXTRACTOR_REVISION),
        ("go", lang::go::EXTRACTOR_REVISION),
        ("html", lang::html::EXTRACTOR_REVISION),
        ("javascript", lang::javascript::EXTRACTOR_REVISION),
        ("json", lang::json::EXTRACTOR_REVISION),
        ("markdown", lang::markdown::EXTRACTOR_REVISION),
        ("mcp_config", lang::mcp_config::EXTRACTOR_REVISION),
        ("python", lang::python::EXTRACTOR_REVISION),
        ("rust", lang::rust::EXTRACTOR_REVISION),
        ("toml", lang::toml::EXTRACTOR_REVISION),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_languages_have_stable_keys() {
        for language in [
            "rust",
            "go",
            "python",
            "javascript",
            "typescript",
            "markdown",
            "json",
            "toml",
            "html",
            "css",
            "c",
            "mcp_config",
        ] {
            let key = language_cache_key(language).unwrap_or_else(|| panic!("{language}"));
            assert!(key.starts_with(language), "{key}");
            assert!(key.contains(":r1:"), "{key}");
        }
        assert!(language_cache_key("php").is_none());
    }

    #[test]
    fn revisions_are_sorted_and_complete() {
        let revisions = language_revisions();
        let mut sorted = revisions.clone();
        sorted.sort_by(|left, right| left.0.cmp(right.0));
        assert_eq!(revisions, sorted);
        assert!(
            revisions
                .iter()
                .any(|(language, revision)| { *language == "markdown" && *revision == 1 })
        );
    }
}
