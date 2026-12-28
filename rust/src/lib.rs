//! Rust-модули ai-reviewer.
//!
//! Архитектура миграции: каждый Rust-модуль — автономный бинарь,
//! принимающий JSON на stdin и отдающий JSON на stdout; JS вызывает
//! его через execFile (см. rust/src/bin/).
//!
//! Фаза 0: только загрузка fixture-кейсов (парсер реальных meta.json /
//! findings.json из fixtures/). Логика сравнения появится в Фазе 1
//! после порта diff/findings из lib/*.mjs.

pub mod absent_path;
pub mod access_floor;
pub mod actionability;
pub mod astgrep;
pub mod benchmark;
pub mod blast_findings;
pub mod callees;
pub mod config;
pub mod context_window;
pub mod contract;
pub mod cost;
pub mod cues;
pub mod diff;
pub mod engine;
pub mod export;
pub mod feedback;
pub mod feedback_schema;
pub mod findings;
pub mod fixtures;
pub mod fp_filter;
pub mod fp_patterns;
pub mod gate_judge;
pub mod github;
pub mod graphify;
pub mod history;
pub mod icons;
pub mod js_regex;
pub mod json_bin;
pub mod json_repair;
pub mod llm;
pub mod lockfile_registry;
pub mod metrics;
pub mod prescan;
pub mod prompt;
pub mod prompt_layout;
pub mod report;
pub mod review_mcp;
pub mod router;
pub mod specialists;
pub mod sticky;
pub mod structure;
pub mod structure_assessments;
pub mod structure_context;
pub mod structure_drift;
pub mod structure_evidence;
pub mod structure_export;
pub mod structure_graphify;
pub mod structure_identity;
pub mod structure_lcov;
pub mod structure_mcp;
pub mod structure_mutation;
pub mod structure_protocol;
pub mod structure_scip;
pub mod structure_tests;
pub mod symbol_cards;
pub mod triage;
pub mod verifier;
