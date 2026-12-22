//! Движки запуска моделей за одним интерфейсом.
//!
//! Все внешние движки говорят по OpenAI-протоколу, поэтому чат и замеры будут общими.
//! Раскладывать одну модель между машинами умеет только llama.cpp (позже — bfmoe).
//! Свой движок bfmoe пока считает только на этом ПК.

pub mod bfmoe;
pub mod chat;
pub mod diagnose;
mod engine;
pub mod exl3;
pub mod launch;
pub mod llama;
pub mod params;
pub mod presets;
pub mod ready;
pub mod runtimes;
pub mod server;
pub mod strata;
pub mod tune;

pub use engine::{
    detect_all, Engine, EngineStatus, Health, LlamaCpp, LmStudio, Ollama, OpenAiCompatible,
};
