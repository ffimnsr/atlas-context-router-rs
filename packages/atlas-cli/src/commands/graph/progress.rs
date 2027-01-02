use std::sync::{Arc, Mutex};

use atlas_engine::{BuildProgressCallback, BuildProgressEvent};

use crate::commands::progress::CliProgressState;

pub(crate) struct GraphBuildProgress {
    state: Mutex<CliProgressState>,
}

impl GraphBuildProgress {
    pub(crate) fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(CliProgressState::new(enabled)),
        })
    }

    pub(crate) fn callback(self: &Arc<Self>) -> BuildProgressCallback {
        let this = Arc::clone(self);
        Arc::new(move |event| this.observe(event))
    }

    fn observe(&self, event: BuildProgressEvent) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            BuildProgressEvent::ScanStarted => {
                state.update("scan", "Scanning repository...");
                if state.is_plain() {
                    eprintln!("Scanning repository...");
                }
            }
            BuildProgressEvent::ScanCompleted { total_files } => {
                state.update("scan", format!("Found {total_files} files"));
                if state.is_plain() {
                    eprintln!("Found {total_files} files");
                }
            }
            BuildProgressEvent::ParseStarted { total_files } => {
                state.update(format!("0/{total_files}"), "Parsing files...");
                if state.is_plain() {
                    eprintln!("Parsing {total_files} files...");
                }
            }
            BuildProgressEvent::BatchCompleted {
                parsed_batch: _,
                total_parsed,
                total_files,
            } => {
                state.update(format!("{total_parsed}/{total_files}"), "Parsing files...");
                if state.is_plain() && (total_parsed % 250 == 0 || total_parsed == total_files) {
                    eprintln!("Parsed {total_parsed}/{total_files} files");
                }
            }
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
                state.update("post", label);
                if state.is_plain() {
                    eprintln!("{label}");
                }
            }
            BuildProgressEvent::Finished => {
                state.finish();
            }
        }
    }

    pub(crate) fn finish(&self) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.finish();
    }
}

#[cfg(test)]
mod tests {
    use indicatif::ProgressDrawTarget;

    use super::*;

    #[test]
    fn graph_progress_updates_spinner_across_build_phases() {
        let progress = GraphBuildProgress {
            state: Mutex::new(CliProgressState::spinner_with_target(
                ProgressDrawTarget::hidden(),
            )),
        };

        progress.observe(BuildProgressEvent::ScanStarted);
        {
            let state = progress.state.lock().expect("progress lock");
            let spinner = state.spinner_ref().expect("spinner");
            assert_eq!(spinner.prefix(), "scan");
            assert_eq!(spinner.message(), "Scanning repository...");
        }

        progress.observe(BuildProgressEvent::ParseStarted { total_files: 10 });
        progress.observe(BuildProgressEvent::BatchCompleted {
            parsed_batch: 4,
            total_parsed: 4,
            total_files: 10,
        });
        {
            let state = progress.state.lock().expect("progress lock");
            let spinner = state.spinner_ref().expect("spinner");
            assert_eq!(spinner.prefix(), "4/10");
            assert_eq!(spinner.message(), "Parsing files...");
        }

        progress.observe(BuildProgressEvent::PostProcessStarted {
            phase: "call_targets",
        });
        {
            let state = progress.state.lock().expect("progress lock");
            let spinner = state.spinner_ref().expect("spinner");
            assert_eq!(spinner.prefix(), "post");
            assert_eq!(spinner.message(), "Reconciling call targets...");
        }

        progress.observe(BuildProgressEvent::Finished);
        let state = progress.state.lock().expect("progress lock");
        assert!(state.spinner_ref().expect("spinner").is_finished());
    }
}
