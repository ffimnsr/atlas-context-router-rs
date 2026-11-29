use std::io::{self, IsTerminal};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atlas_engine::{BuildProgressCallback, BuildProgressEvent};
use indicatif::{ProgressBar, ProgressStyle};

enum GraphBuildProgressState {
    Hidden,
    Plain,
    Bar(ProgressBar),
}

pub(crate) struct GraphBuildProgress {
    state: Mutex<GraphBuildProgressState>,
}

impl GraphBuildProgress {
    pub(crate) fn new(enabled: bool) -> Arc<Self> {
        let state = if !enabled {
            GraphBuildProgressState::Hidden
        } else if io::stderr().is_terminal() {
            let bar = ProgressBar::new(0);
            bar.set_style(
                ProgressStyle::with_template(
                    "{spinner:.cyan} [{elapsed_precise}] {wide_bar:.cyan/blue} {pos}/{len} {msg}",
                )
                .unwrap_or_else(|_| ProgressStyle::default_bar())
                .progress_chars("=>-"),
            );
            bar.enable_steady_tick(Duration::from_millis(80));
            GraphBuildProgressState::Bar(bar)
        } else {
            GraphBuildProgressState::Plain
        };
        Arc::new(Self {
            state: Mutex::new(state),
        })
    }

    pub(crate) fn callback(self: &Arc<Self>) -> BuildProgressCallback {
        let this = Arc::clone(self);
        Arc::new(move |event| this.observe(event))
    }

    fn observe(&self, event: BuildProgressEvent) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            BuildProgressEvent::ScanStarted => match &mut *state {
                GraphBuildProgressState::Bar(bar) => {
                    bar.set_message("Scanning repository...");
                }
                GraphBuildProgressState::Plain => {
                    eprintln!("Scanning repository...");
                }
                GraphBuildProgressState::Hidden => {}
            },
            BuildProgressEvent::ScanCompleted { total_files } => match &mut *state {
                GraphBuildProgressState::Bar(bar) => {
                    bar.set_message(format!("Found {total_files} files"));
                }
                GraphBuildProgressState::Plain => {
                    eprintln!("Found {total_files} files");
                }
                GraphBuildProgressState::Hidden => {}
            },
            BuildProgressEvent::ParseStarted { total_files } => match &mut *state {
                GraphBuildProgressState::Bar(bar) => {
                    bar.set_length(total_files as u64);
                    bar.set_position(0);
                    bar.set_message("Parsing files...");
                }
                GraphBuildProgressState::Plain => {
                    eprintln!("Parsing {total_files} files...");
                }
                GraphBuildProgressState::Hidden => {}
            },
            BuildProgressEvent::BatchCompleted {
                parsed_batch: _,
                total_parsed,
                total_files,
            } => match &mut *state {
                GraphBuildProgressState::Bar(bar) => {
                    bar.set_position(total_parsed as u64);
                    bar.set_message(format!("Parsing ({total_parsed}/{total_files})"));
                }
                GraphBuildProgressState::Plain => {
                    if total_parsed % 250 == 0 || total_parsed == total_files {
                        eprintln!("Parsed {total_parsed}/{total_files} files");
                    }
                }
                GraphBuildProgressState::Hidden => {}
            },
            BuildProgressEvent::PostProcessStarted { phase } => {
                let label = match phase {
                    "package_owners" => "Linking package owners...",
                    "import_edges" => "Resolving imports...",
                    "heritage" => "Resolving type inheritance...",
                    "call_targets" => "Reconciling call targets...",
                    "reference_edges" => "Resolving references...",
                    "doc_mentions" => "Linking markdown doc mentions...",
                    "fold_duplicates" => "Folding duplicate edges...",
                    other => other,
                };
                match &mut *state {
                    GraphBuildProgressState::Bar(bar) => {
                        bar.set_message(label.to_owned());
                    }
                    GraphBuildProgressState::Plain => {
                        eprintln!("{label}");
                    }
                    GraphBuildProgressState::Hidden => {}
                }
            }
            BuildProgressEvent::Finished => {
                if let GraphBuildProgressState::Bar(bar) = &mut *state {
                    bar.finish_and_clear();
                }
            }
        }
    }

    pub(crate) fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let GraphBuildProgressState::Bar(bar) = &mut *state {
            bar.finish_and_clear();
        }
    }
}
