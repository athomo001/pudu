//! Core de Pudu: vault, perfiles y SSH. No depende de la interfaz (SDD §7.0).
pub mod db;
pub mod desktop;
pub mod files;
pub mod import;
pub mod model;
pub mod monitor;
pub mod net;
pub mod sponsor;
pub mod ssh;
mod tls;
pub mod update;
pub mod vault;
