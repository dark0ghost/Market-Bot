//! ML inference: FinBERT ONNX session pool (`session`) with file-watch
//! hot-reload, and the NLP tokenization/classification wrapper (`nlp`).
//!
//! Extracted from `trader-bot`: inference is the heaviest dependency subtree
//! (ort, tokenizers, ndarray) and is domain-agnostic — it knows nothing about
//! trading. Inference runs on `spawn_blocking` at the call sites.

pub mod nlp;
pub mod session;
