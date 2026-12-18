use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

/// Displays an error and each of its sources, joined by `": "`.
///
/// Use it to render errors for logs, UI labels and returned `String` values.
/// The text is the same as `anyhow`'s `{:#}`.
pub fn error_chain(error: &dyn Error) -> impl Display + '_ { ErrorChain(error) }

struct ErrorChain<'a>(&'a dyn Error);

impl Display for ErrorChain<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)?;
        let mut source = self.0.source();
        while let Some(cause) = source {
            write!(formatter, ": {cause}")?;
            source = cause.source();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use thiserror::Error;

    use super::error_chain;

    #[derive(Debug, Error)]
    #[error("inner")]
    struct InnerError;

    #[derive(Debug, Error)]
    #[error("outer")]
    struct OuterError(#[source] InnerError);

    #[test]
    fn leaf_error_displays_its_message() {
        assert_eq!(error_chain(&InnerError).to_string(), "inner");
    }

    #[test]
    fn error_chain_displays_the_outer_error_and_its_source() {
        assert_eq!(
            error_chain(&OuterError(InnerError)).to_string(),
            "outer: inner"
        );
    }
}
