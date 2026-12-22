//! The MCP Apps every workspace gets: `rigo-mcp <presentation|markdown|spreadsheet|pdf|image>`
//! serves one of them over standard input and output.
//!
//! Ported from `mcp-servers` in Doable (MIT, (c) 2026 Doable Works LLC).

mod chrome;
mod deck;
mod image;
mod js;
mod limits;
mod markdown;
mod palette;
mod pdf;
mod pptx;
mod server;
mod slides;
mod spreadsheet;
mod ui;

use std::{process::ExitCode, sync::Arc};

use tokio::{
    io::{BufReader, stdin, stdout},
    signal::unix::{SignalKind, signal},
};

use server::{App, serve};

async fn run(app: Arc<impl App>) -> std::io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        served = serve(app, BufReader::new(stdin()), stdout()) => served,
        _ = terminate.recv() => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

async fn start(name: &str) -> std::io::Result<()> {
    match name {
        "presentation" => run(Arc::new(deck::Deck)).await,
        "markdown" => run(Arc::new(markdown::Markdown)).await,
        "spreadsheet" => run(Arc::new(spreadsheet::Spreadsheet)).await,
        "image" => run(Arc::new(image::Image::from_env())).await,
        "pdf" => {
            let pdf = Arc::new(pdf::Pdf::default());
            let served = run(pdf.clone()).await;
            pdf.stop().await;
            served
        }
        _ => Err(std::io::Error::other("usage: rigo-mcp <presentation|markdown|spreadsheet|pdf|image>")),
    }
}

fn main() -> ExitCode {
    let name = std::env::args().nth(1).unwrap_or_default();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build();
    let result = runtime.and_then(|runtime| {
        let result = runtime.block_on(start(&name));
        // Standard input is read on a thread that cannot be interrupted.
        runtime.shutdown_background();
        result
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
