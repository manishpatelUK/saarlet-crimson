//! Crimson's long-term memory: a graph of the project's code and of notes, kept in memory-mapped
//! segment files, searched by words and by embeddings.

pub mod extract;
pub mod memory;
pub mod store;

pub use memory::{Embedder, IndexReport, Memory};
