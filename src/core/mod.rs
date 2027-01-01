//! Everything the application does, with no dependency on the UI. All calls here block; the UI
//! runs them on background threads.

pub mod books;
pub mod catalog;
pub mod config;
pub mod filter;
mod fuzzy;
pub mod genres;
pub mod inpx;
pub mod journal;
pub mod library;
pub mod progress;
mod restore;
pub mod search;
pub mod server;
pub mod torrserve;
pub mod update;
