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
                state.set_message("Scanning repository...");
                if state.is_plain() {
                    eprintln!("Scanning repository...");
                }
            }
            BuildProgressEvent::ScanCompleted { total_files } => {
                state.set_message(format!("Found {total_files} files"));
                if state.is_plain() {
                    eprintln!("Found {total_files} files");
                }
            }
            BuildProgressEvent::ParseStarted { total_files } => {
                state.switch_to_bounded(total_files as u64, "Parsing files...");
                if state.is_plain() {
                    eprintln!("Parsing {total_files} files...");
                }
            }
            BuildProgressEvent::BatchCompleted {
                parsed_batch: _,
                total_parsed,
                total_files,
            } => {
                state.set_position(total_parsed as u64);
                state.set_message("Parsing files...");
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
                state.set_message(label.to_owned());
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
