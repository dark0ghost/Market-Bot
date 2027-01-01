use anyhow::{Context, Result};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::{GraphOptimizationLevel, SessionBuilder};
use ort::value::Tensor;
use std::path::Path;
#[cfg(feature = "ort-system-dylib")]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Locate the highest-versioned system ONNX Runtime shared library
/// (`libonnxruntime.so.1.*`, as shipped by `libonnxruntime-dev`).
#[cfg(feature = "ort-system-dylib")]
fn find_system_ort_dylib() -> Option<PathBuf> {
    let search_dirs = ["/usr/lib/x86_64-linux-gnu", "/lib/x86_64-linux-gnu"];
    search_dirs
        .iter()
        .filter_map(|dir| {
            let mut matches: Vec<PathBuf> = std::fs::read_dir(dir)
                .ok()?
                .filter_map(|e| e.ok())
                .filter(|e| {
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    name.starts_with("libonnxruntime.so.1.") && e.path().is_file()
                })
                .map(|e| e.path())
                .collect();
            matches.sort();
            matches.pop()
        })
        .next()
}

/// With the `ort-system-dylib` feature, ort dlopens the ONNX Runtime library at
/// runtime. Without `libonnxruntime-dev` the host only ships a versioned file
/// (e.g. `libonnxruntime.so.1.21`), which the default dlopen name
/// `libonnxruntime.so` does not resolve. Point `ORT_DYLIB_PATH` at the first
/// versioned library found so the bot works out of the box on Debian-family
/// hosts; an explicit `ORT_DYLIB_PATH` set by the caller always wins.
#[cfg(feature = "ort-system-dylib")]
fn configure_ort_dylib() {
    if std::env::var_os("ORT_DYLIB_PATH").is_some_and(|v| !v.is_empty()) {
        return;
    }
    if let Some(path) = find_system_ort_dylib() {
        log::info!("Using system ONNX Runtime dylib: {}", path.display());
        // SAFETY: runs once during process startup, before any ORT API call and
        // before inference threads exist; no other thread reads the environment
        // concurrently. `set_var` is `unsafe` in edition 2024.
        unsafe { std::env::set_var("ORT_DYLIB_PATH", &path) };
    }
    // Otherwise leave it unset: ort falls back to dlopen("libonnxruntime.so"),
    // which works when libonnxruntime-dev (unversioned symlink) is installed,
    // and produces its own descriptive error if nothing is found.
}

pub struct OrtSessionPool {
    session: Arc<Mutex<Session>>,
    /// ORT allows exactly one environment per process; sessions are built
    /// against it, including on hot-reload.
    environment: Environment,
    model_path: String,
    num_threads: usize,
}

impl OrtSessionPool {
    pub fn new(model_path: &str, num_threads: usize) -> Result<Self> {
        #[cfg(feature = "ort-system-dylib")]
        configure_ort_dylib();
        let environment = ort::init().build().context("ORT environment init failed")?;
        let session = Self::build_session(model_path, num_threads, &environment)?;
        Ok(Self {
            session: Arc::new(Mutex::new(session)),
            environment,
            model_path: model_path.to_string(),
            num_threads,
        })
    }

    fn build_session(
        model_path: &str,
        num_threads: usize,
        environment: &Environment,
    ) -> Result<Session> {
        SessionBuilder::new(environment)
            .context("ORT init failed")?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow::anyhow!("ORT opt level: {e}"))?
            .with_intra_threads(num_threads)
            .map_err(|e| anyhow::anyhow!("ORT threads: {e}"))?
            .commit_from_file(model_path)
            .context("ORT model load failed")
    }

    pub fn reload(&self) -> Result<()> {
        let new = Self::build_session(&self.model_path, self.num_threads, &self.environment)?;
        let mut session = self
            .session
            .lock()
            .map_err(|e| anyhow::anyhow!("ORT session lock poisoned: {e}"))?;
        *session = new;
        Ok(())
    }

    pub fn run(
        &self,
        input_ids: Vec<i64>,
        attention_mask: Vec<i64>,
        seq_len: usize,
    ) -> Result<ndarray::Array2<f32>> {
        let shape = vec![1i64, seq_len as i64];
        let in_ids = Tensor::from_array((shape.clone(), input_ids))
            .context("ORT create input_ids tensor")?;
        let attn = Tensor::from_array((shape, attention_mask))
            .context("ORT create attention_mask tensor")?;

        let mut session = self
            .session
            .lock()
            .map_err(|e| anyhow::anyhow!("ORT session lock poisoned: {e}"))?;
        let outputs = session
            .run(ort::inputs! {
                "input_ids" => in_ids,
                "attention_mask" => attn,
            })
            .context("ORT inference failed")?;

        let (logits_shape, logits_data) = outputs["logits"]
            .try_extract_tensor::<f32>()
            .context("ORT extract logits failed")?;

        let dims: Vec<usize> = logits_shape.iter().map(|d| *d as usize).collect();
        let logits = ndarray::Array2::from_shape_vec((dims[0], dims[1]), logits_data.to_vec())?;

        Ok(logits)
    }

    pub fn spawn_watcher(self: Arc<Self>, path: &str) {
        use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
        let path = path.to_string();
        std::thread::spawn(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut watcher = match RecommendedWatcher::new(tx, Config::default()) {
                Ok(w) => w,
                Err(e) => {
                    log::error!("Failed to create file watcher: {e}");
                    return;
                }
            };
            if watcher
                .watch(Path::new(&path), RecursiveMode::NonRecursive)
                .is_err()
            {
                log::error!("Failed to watch model file: {path}");
                return;
            }
            for event in rx {
                if let Ok(Event {
                    kind: EventKind::Modify(_),
                    ..
                }) = event
                {
                    log::info!("Model file changed, reloading: {path}");
                    if let Err(e) = self.reload() {
                        log::error!("Model reload failed: {e}");
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke test for the whole ONNX Runtime bootstrap: dylib loading +
    /// version negotiation under `ort-system-dylib`, or the statically linked
    /// binaries under the default `ort-download-binaries`.
    ///
    /// Under `ort-system-dylib` the library must be provided by the host; if
    /// neither `ORT_DYLIB_PATH` nor a system library is present (e.g. a bare
    /// `ubuntu-latest` CI runner), there is nothing to smoke-test, so the test
    /// skips instead of failing. CI installs ONNX Runtime to exercise the
    /// real dlopen path; see `.github/workflows/ci.yml`.
    #[test]
    fn ort_environment_initializes() {
        #[cfg(feature = "ort-system-dylib")]
        {
            if !std::env::var_os("ORT_DYLIB_PATH").is_some_and(|v| !v.is_empty())
                && find_system_ort_dylib().is_none()
            {
                eprintln!(
                    "skipping ort_environment_initializes: `ort-system-dylib` is enabled, \
                     but no ONNX Runtime dylib is installed on this host"
                );
                return;
            }
            configure_ort_dylib();
        }
        let _env = ort::init().build().expect("ORT environment init");
    }
}
