//! Rich configuration errors with file, line, column, caret spans, and typo suggestions.

use miette::{Diagnostic, NamedSource, SourceSpan};
use thiserror::Error;

/// Convenience result alias for configuration loading and validation.
pub type ConfigResult<T> = Result<T, ConfigError>;

/// Detailed YAML parse or validation diagnostic with source location.
#[derive(Debug, Error, Diagnostic)]
#[error("{message}")]
pub struct YamlDiagnostic {
    /// Primary error headline.
    pub message: String,
    /// Source file contents for rendering.
    #[source_code]
    pub src: NamedSource<String>,
    /// Byte span highlighting the bad token or line.
    #[label("{label}")]
    pub span: SourceSpan,
    /// Inline caret annotation (for example a typo suggestion).
    pub label: String,
    /// Optional help footer.
    #[help]
    pub help: Option<String>,
}

/// Errors returned while reading, parsing, or validating `lapctl` YAML files.
#[derive(Debug, Error, Diagnostic)]
pub enum ConfigError {
    /// YAML syntax or schema validation failure with source snippet and caret.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Yaml(Box<YamlDiagnostic>),

    /// Missing file or I/O error while reading config.
    #[error("could not read config file `{path}`: {source}")]
    #[diagnostic(help("check that the repository path is correct or run `lapctl init`"))]
    Io {
        /// File path that could not be read.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Requested profile was not defined in `lapctl.yaml`.
    #[error("unknown profile `{profile}`")]
    #[diagnostic(help("{help}"))]
    UnknownProfile {
        /// Requested profile name.
        profile: String,
        /// Help listing valid profiles.
        help: String,
    },

    /// Semantic validation error after YAML parsing.
    #[error("{message}")]
    Semantic {
        /// Primary error headline.
        message: String,
        /// Suggested fix.
        #[help]
        help: Option<String>,
    },
}

/// Convert a 1-indexed `(line, col)` into a `SourceSpan` pointing to a token.
pub fn line_col_to_span(
    source: &str,
    line: usize,
    col: usize,
    token_hint: Option<&str>,
) -> SourceSpan {
    let target_line = line.saturating_sub(1);
    let mut offset = 0usize;
    let mut line_str = "";

    for (idx, current) in source.split_inclusive('\n').enumerate() {
        if idx == target_line {
            line_str = current;
            break;
        }
        offset += current.len();
    }

    if let Some(tok) = token_hint
        && !tok.is_empty()
        && let Some(pos) = line_str.find(tok)
    {
        return (offset + pos, tok.len()).into();
    }

    let col_offset = col.saturating_sub(1).min(line_str.len());
    let start = offset + col_offset;
    let remaining = &line_str[col_offset..];
    let len = remaining
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ',' | '}' | ']' | ':'))
        .map(char::len_utf8)
        .sum::<usize>()
        .max(1)
        .min(source.len().saturating_sub(start).max(1));

    (start.min(source.len()), len).into()
}

/// Suggest the closest candidate string using Levenshtein distance.
pub fn did_you_mean<'a>(input: &str, candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .map(|cand| (cand, strsim::levenshtein(input, cand)))
        .filter(|(_, dist)| *dist <= 2)
        .min_by_key(|(_, dist)| *dist)
        .map(|(cand, _)| cand)
}
