use std::borrow::Cow;
use std::io::{self, IsTerminal};
use std::time::Duration;

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

const STATUS_SPINNER_TEMPLATE: &str =
    "{spinner:.green} [{prefix:.bold.dim}] {wide_msg:.cyan/blue} ";
const STATUS_SPINNER_TICK_CHARS: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏⦿";
const STATUS_SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(80);

pub(crate) fn spinner_style() -> ProgressStyle {
    ProgressStyle::with_template(STATUS_SPINNER_TEMPLATE)
        .unwrap_or_else(|_| ProgressStyle::default_spinner())
        .tick_chars(STATUS_SPINNER_TICK_CHARS)
}

pub(crate) enum CliProgressState {
    Hidden,
    Plain,
    Spinner(ProgressBar),
}

impl CliProgressState {
    pub(crate) fn new(enabled: bool) -> Self {
        if !enabled {
            Self::Hidden
        } else if io::stderr().is_terminal() {
            Self::spinner_with_target(ProgressDrawTarget::stderr())
        } else {
            Self::Plain
        }
    }

    pub(crate) fn spinner_with_target(target: ProgressDrawTarget) -> Self {
        let spinner = ProgressBar::with_draw_target(None, target);
        spinner.set_style(spinner_style());
        spinner.set_prefix("atlas");
        spinner.enable_steady_tick(STATUS_SPINNER_TICK_INTERVAL);
        Self::Spinner(spinner)
    }

    pub(crate) fn update(
        &self,
        prefix: impl Into<Cow<'static, str>>,
        msg: impl Into<Cow<'static, str>>,
    ) {
        if let Self::Spinner(spinner) = self {
            spinner.set_prefix(prefix.into());
            spinner.set_message(msg.into());
        }
    }

    pub(crate) fn finish(&self) {
        if let Self::Spinner(spinner) = self {
            spinner.finish_and_clear();
        }
    }

    pub(crate) fn is_spinner(&self) -> bool {
        matches!(self, Self::Spinner(_))
    }

    pub(crate) fn is_plain(&self) -> bool {
        matches!(self, Self::Plain)
    }

    #[cfg(test)]
    pub(crate) fn spinner_ref(&self) -> Option<&ProgressBar> {
        match self {
            Self::Spinner(spinner) => Some(spinner),
            Self::Hidden | Self::Plain => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_progress_state_is_hidden() {
        let state = CliProgressState::new(false);
        assert!(!state.is_spinner());
        assert!(!state.is_plain());
        assert!(state.spinner_ref().is_none());
    }

    #[test]
    fn spinner_updates_prefix_and_message_in_place() {
        let state = CliProgressState::spinner_with_target(ProgressDrawTarget::hidden());
        assert!(state.is_spinner());
        assert!(!state.is_plain());

        state.update("1/4", "Parsing files...");
        let spinner = state.spinner_ref().expect("spinner should exist");
        assert_eq!(spinner.prefix(), "1/4");
        assert_eq!(spinner.message(), "Parsing files...");

        state.update("post", "Resolving imports...");
        assert_eq!(spinner.prefix(), "post");
        assert_eq!(spinner.message(), "Resolving imports...");

        state.finish();
        assert!(spinner.is_finished());
    }
}
