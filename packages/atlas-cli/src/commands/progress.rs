use std::borrow::Cow;
use std::io::{self, IsTerminal};
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};

pub(crate) fn indeterminate_style() -> ProgressStyle {
    ProgressStyle::with_template("[{wide_bar:.cyan/blue}] {msg} [{elapsed}]")
        .unwrap_or_else(|_| ProgressStyle::default_bar())
        .progress_chars("=> ")
}

pub(crate) fn progress_style() -> ProgressStyle {
    ProgressStyle::with_template(
        "[{wide_bar:.cyan/blue}] {percent:>3}% ({pos}/{len}) {msg} [{elapsed}]",
    )
    .unwrap_or_else(|_| ProgressStyle::default_bar())
    .progress_chars("=> ")
}

pub(crate) enum CliProgressState {
    Hidden,
    Plain,
    Bar(ProgressBar),
}

impl CliProgressState {
    pub(crate) fn new(enabled: bool) -> Self {
        if !enabled {
            Self::Hidden
        } else if io::stderr().is_terminal() {
            let bar = ProgressBar::new(0);
            bar.set_style(indeterminate_style());
            bar.enable_steady_tick(Duration::from_millis(80));
            Self::Bar(bar)
        } else {
            Self::Plain
        }
    }

    pub(crate) fn switch_to_bounded(&self, total: u64, msg: impl Into<Cow<'static, str>>) {
        if let Self::Bar(bar) = self {
            bar.set_style(progress_style());
            bar.set_length(total);
            bar.set_position(0);
            bar.set_message(msg.into());
        }
    }

    pub(crate) fn set_position(&self, pos: u64) {
        if let Self::Bar(bar) = self {
            bar.set_position(pos);
        }
    }

    pub(crate) fn set_length(&self, len: u64) {
        if let Self::Bar(bar) = self {
            bar.set_length(len);
        }
    }

    pub(crate) fn set_message(&self, msg: impl Into<Cow<'static, str>>) {
        if let Self::Bar(bar) = self {
            bar.set_message(msg.into());
        }
    }

    pub(crate) fn finish(&self) {
        if let Self::Bar(bar) = self {
            bar.finish_and_clear();
        }
    }

    pub(crate) fn is_bar(&self) -> bool {
        matches!(self, Self::Bar(_))
    }

    pub(crate) fn is_plain(&self) -> bool {
        matches!(self, Self::Plain)
    }
}
