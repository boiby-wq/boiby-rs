// No console window on Windows release builds.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

//! Boiby: desktop and iOS entry point. The app itself lives in the library (`lib.rs`),
//! which Android loads directly as a `cdylib`.

fn main() {
    boiby::run();
}
