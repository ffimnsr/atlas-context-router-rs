use std::collections::{BTreeMap, BTreeSet};

use atlas_parser::{ExternalExtractor, ParserRegistry};
use camino::Utf8PathBuf;

pub(crate) struct OffloadedLanguageCheck {
    pub(crate) ok: bool,
    pub(crate) detail: String,
    pub(crate) issue_code: Option<&'static str>,
}

pub(crate) fn check_tracked_files(
    files: &[Utf8PathBuf],
    registry: &ParserRegistry,
) -> OffloadedLanguageCheck {
    let offloaded = offloaded_extensions();
    let mut missing: BTreeMap<&'static str, usize> = BTreeMap::new();

    for file in files {
        let Some(extension) = file.extension() else {
            continue;
        };
        let Some(extension) = offloaded
            .iter()
            .copied()
            .find(|candidate| *candidate == extension)
        else {
            continue;
        };
        if registry.supports(file.as_str()) {
            continue;
        }
        *missing.entry(extension).or_default() += 1;
    }

    if missing.is_empty() {
        return OffloadedLanguageCheck {
            ok: true,
            detail: "all tracked offloaded-language files have registered parsers".to_owned(),
            issue_code: None,
        };
    }

    let detail = missing
        .iter()
        .map(|(extension, count)| format!(".{extension} ({count})"))
        .collect::<Vec<_>>()
        .join(", ");
    OffloadedLanguageCheck {
        ok: false,
        detail: format!(
            "tracked offloaded-language files have no registered parser: {detail}; \
             add [parsers.external] extractor profiles"
        ),
        issue_code: Some("unregistered_offloaded_language"),
    }
}

/// Extensions that are variants of a language Atlas already understands.
///
/// Each entry records the extension, its canonical language, and the external
/// profile that must be enabled first when the language is not bundled.
const EXTENSION_HINTS: &[(&str, &str, Option<ExternalExtractor>)] = &[
    ("mts", "typescript", None),
    ("cts", "typescript", None),
    ("pyi", "python", None),
    ("h", "c", None),
    ("hh", "cpp", Some(ExternalExtractor::Cpp)),
    ("hpp", "cpp", Some(ExternalExtractor::Cpp)),
    ("hxx", "cpp", Some(ExternalExtractor::Cpp)),
    ("cc", "cpp", Some(ExternalExtractor::Cpp)),
    ("cxx", "cpp", Some(ExternalExtractor::Cpp)),
    ("zsh", "bash", Some(ExternalExtractor::Bash)),
    ("ksh", "bash", Some(ExternalExtractor::Bash)),
    ("sc", "scala", Some(ExternalExtractor::Scala)),
    ("php", "php", Some(ExternalExtractor::Php)),
    ("rb", "ruby", Some(ExternalExtractor::Ruby)),
    ("cs", "csharp", Some(ExternalExtractor::CSharp)),
    ("java", "java", Some(ExternalExtractor::Java)),
    ("scala", "scala", Some(ExternalExtractor::Scala)),
    ("sql", "sql", Some(ExternalExtractor::Sql)),
];

/// Build a one-line `[parsers]` suggestion for the top unclassified extensions
/// that have a known language owner. Returns `None` when nothing is actionable.
pub(crate) fn alias_suggestions(
    files: &[Utf8PathBuf],
    registry: &ParserRegistry,
) -> Option<String> {
    let mut unclassified: BTreeMap<String, usize> = BTreeMap::new();
    for file in files {
        if registry.supports(file.as_str()) {
            continue;
        }
        let Some(extension) = file.extension() else {
            continue;
        };
        let extension = extension.to_ascii_lowercase();
        if hint_for(&extension).is_some() {
            *unclassified.entry(extension).or_default() += 1;
        }
    }

    let mut ranked: Vec<(String, usize)> = unclassified.into_iter().collect();
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    ranked.truncate(5);
    if ranked.is_empty() {
        return None;
    }

    let mut profiles: BTreeSet<&'static str> = BTreeSet::new();
    let mut aliases: Vec<String> = Vec::new();
    for (extension, _) in &ranked {
        let Some((language, profile)) = hint_for(extension) else {
            continue;
        };
        match profile {
            Some(extractor) => {
                profiles.insert(extractor.language_name());
                if !extractor.default_extensions().contains(&extension.as_str()) {
                    aliases.push(format!("{extension} = \"{language}\""));
                }
            }
            None => aliases.push(format!("{extension} = \"{language}\"")),
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if !profiles.is_empty() {
        let snippets = profiles
            .into_iter()
            .map(|language| format!("[[parsers.external]] extractor = \"{language}\""))
            .collect::<Vec<_>>()
            .join("; ");
        parts.push(format!("enable {snippets}"));
    }
    if !aliases.is_empty() {
        parts.push(format!(
            "[parsers.extension_language] {}",
            aliases.join("; ")
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" then "))
    }
}

fn hint_for(extension: &str) -> Option<(&'static str, Option<ExternalExtractor>)> {
    EXTENSION_HINTS
        .iter()
        .find(|(candidate, _, _)| *candidate == extension)
        .map(|(_, language, profile)| (*language, *profile))
}

fn offloaded_extensions() -> Vec<&'static str> {
    [
        ExternalExtractor::Php,
        ExternalExtractor::Cpp,
        ExternalExtractor::CSharp,
        ExternalExtractor::Java,
        ExternalExtractor::Scala,
        ExternalExtractor::Ruby,
        ExternalExtractor::Bash,
    ]
    .into_iter()
    .flat_map(|extractor| extractor.default_extensions().iter().copied())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_offloaded_extensions_without_registered_parsers() {
        let files = vec![
            Utf8PathBuf::from("src/app.php"),
            Utf8PathBuf::from("src/native.cpp"),
            Utf8PathBuf::from("src/main.rs"),
        ];
        let check = check_tracked_files(&files, &ParserRegistry::with_defaults());

        assert!(!check.ok);
        assert_eq!(check.issue_code, Some("unregistered_offloaded_language"));
        assert!(check.detail.contains(".php (1)"), "{}", check.detail);
        assert!(check.detail.contains(".cpp (1)"), "{}", check.detail);
    }

    #[test]
    fn suggests_aliases_and_profiles_for_known_unclassified_extensions() {
        let files = vec![
            Utf8PathBuf::from("ui/App.mts"),
            Utf8PathBuf::from("native/code.hpp"),
            Utf8PathBuf::from("scripts/run.zsh"),
            Utf8PathBuf::from("src/main.rs"),
            Utf8PathBuf::from("assets/blob.unknownext"),
        ];
        let snippet = alias_suggestions(&files, &ParserRegistry::with_defaults())
            .expect("known variants should be actionable");

        assert!(snippet.contains("mts = \"typescript\""), "{snippet}");
        assert!(snippet.contains("hpp = \"cpp\""), "{snippet}");
        assert!(snippet.contains("zsh = \"bash\""), "{snippet}");
        assert!(snippet.contains("extractor = \"cpp\""), "{snippet}");
        assert!(snippet.contains("extractor = \"bash\""), "{snippet}");
        assert!(!snippet.contains("unknownext"), "{snippet}");
    }

    #[test]
    fn alias_suggestions_skip_supported_extensions() {
        let files = vec![
            Utf8PathBuf::from("src/main.rs"),
            Utf8PathBuf::from("src/app.py"),
        ];
        assert!(alias_suggestions(&files, &ParserRegistry::with_defaults()).is_none());
    }

    #[test]
    fn passes_when_only_bundled_extensions_are_tracked() {
        let files = vec![
            Utf8PathBuf::from("src/main.rs"),
            Utf8PathBuf::from("src/app.py"),
            Utf8PathBuf::from("src/app.go"),
        ];
        let check = check_tracked_files(&files, &ParserRegistry::with_defaults());

        assert!(check.ok);
        assert_eq!(check.issue_code, None);
    }
}
