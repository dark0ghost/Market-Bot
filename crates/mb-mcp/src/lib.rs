//! MCP clients: the generic transport wrapper (`client` — stdio child and
//! streamable HTTP, `call_tool` with structured/text fallback) and the
//! Perplexica integration (`perplexica` REST searcher, `perplexica_mcp`
//! MCP transport) used by the research and news pipelines.

pub mod client;
pub mod perplexica;
pub mod perplexica_mcp;

pub use perplexica::{ModelConfig, PerplexicaConfig, PerplexicaProvider, PerplexicaSearcher};
