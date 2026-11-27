#![doc = include_str!("../README.md")]

pub mod ast_helpers;
pub mod cache_key;
pub mod external;
pub mod lang;
pub mod parse_runtime;
pub mod query_helpers;
pub mod registry;
pub mod traits;
pub mod tree_cache;

pub use cache_key::{language_cache_key, language_revisions};
pub use external::{
    ExternalAttributeRule, ExternalAttributeTarget, ExternalExtractionMode, ExternalExtractor,
    ExternalImportRule, ExternalLangParser, ExternalParserConfig, ExternalQnStyle,
    ExternalSymbolRule,
};
pub use registry::ParserRegistry;
pub use traits::{LangParser, ParseContext};
pub use tree_cache::TreeCache;
