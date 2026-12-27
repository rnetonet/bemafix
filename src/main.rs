#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bematech;
mod elevation;
mod ports;
mod protocol;
mod repair;
mod service;
mod spooler;
mod ui;
mod win32;

use std::process::ExitCode;

use elevation::Elevation;

fn main() -> ExitCode {
    match elevation::request() {
        Elevation::Granted => {}
        Elevation::Relaunched => return ExitCode::SUCCESS,
        Elevation::Denied => {
            win32::show_error(elevation::DENIED_MESSAGE);
            return ExitCode::FAILURE;
        }
    }
    ui::run();
    ExitCode::SUCCESS
}
