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
        "java" => (
            lang::java::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_java::LANGUAGE).abi_version(),
        ),
        "cpp" => (
            lang::cpp::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_cpp::LANGUAGE).abi_version(),
        ),
        "csharp" => (
            lang::csharp::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_c_sharp::LANGUAGE).abi_version(),
        ),
        "php" => (
            lang::php::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_php::LANGUAGE_PHP).abi_version(),
        ),
        "ruby" => (
            lang::ruby::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_ruby::LANGUAGE).abi_version(),
        ),
        "scala" => (
            lang::scala::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_scala::LANGUAGE).abi_version(),
        ),
        "bash" => (
            lang::bash::EXTRACTOR_REVISION,
            tree_sitter::Language::from(tree_sitter_bash::LANGUAGE).abi_version(),
        ),
        _ => return None,
    };
    Some(format!("{language}:r{revision}:a{abi}"))
}

/// Current revision for every bundled language, sorted by language name.
pub fn language_revisions() -> Vec<(&'static str, u32)> {
    vec![
        ("bash", lang::bash::EXTRACTOR_REVISION),
        ("c", lang::c::EXTRACTOR_REVISION),
        ("cpp", lang::cpp::EXTRACTOR_REVISION),
        ("csharp", lang::csharp::EXTRACTOR_REVISION),
        ("css", lang::css::EXTRACTOR_REVISION),
        ("go", lang::go::EXTRACTOR_REVISION),
        ("html", lang::html::EXTRACTOR_REVISION),
        ("java", lang::java::EXTRACTOR_REVISION),
        ("javascript", lang::javascript::EXTRACTOR_REVISION),
        ("json", lang::json::EXTRACTOR_REVISION),
        ("markdown", lang::markdown::EXTRACTOR_REVISION),
        ("mcp_config", lang::mcp_config::EXTRACTOR_REVISION),
        ("php", lang::php::EXTRACTOR_REVISION),
        ("python", lang::python::EXTRACTOR_REVISION),
        ("ruby", lang::ruby::EXTRACTOR_REVISION),
        ("rust", lang::rust::EXTRACTOR_REVISION),
        ("scala", lang::scala::EXTRACTOR_REVISION),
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
            "java",
            "cpp",
            "csharp",
            "php",
            "ruby",
            "scala",
            "bash",
        ] {
            let key = language_cache_key(language).unwrap_or_else(|| panic!("{language}"));
            assert!(key.starts_with(language), "{key}");
            assert!(key.contains(":r"), "{key}");
        }
        assert!(language_cache_key("yaml").is_none());
    }

    #[test]
    fn revisions_are_sorted_and_complete() {
        let revisions = language_revisions();
        let mut sorted = revisions.clone();
        sorted.sort_by(|left, right| left.0.cmp(right.0));
        assert_eq!(revisions, sorted);
        let languages: std::collections::BTreeSet<&str> =
            revisions.iter().map(|(language, _)| *language).collect();
        for expected in [
            "bash",
            "c",
            "cpp",
            "csharp",
            "css",
            "go",
            "html",
            "java",
            "javascript",
            "json",
            "markdown",
            "mcp_config",
            "php",
            "python",
            "ruby",
            "rust",
            "scala",
            "toml",
        ] {
            assert!(
                languages.contains(expected),
                "missing revision for {expected}"
            );
        }
        for (language, revision) in &revisions {
            assert!(*revision >= 1, "{language} revision");
        }
        assert!(
            revisions
                .iter()
                .any(|(language, revision)| *language == "python" && *revision >= 2)
        );
        assert!(
            revisions
                .iter()
                .any(|(language, revision)| *language == "javascript" && *revision >= 3)
        );
    }
}
