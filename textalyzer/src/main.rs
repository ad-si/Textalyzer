extern crate clap;
extern crate textalyzer;

use std::io::{self, BufWriter, Write};
use std::process;

use clap::Parser;

use textalyzer::run;
use textalyzer::types::{Command, Config};

#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
  #[command(subcommand)]
  command: Option<Command>,
}

fn main() {
  let cli = Cli::parse();

  if let Some(command) = cli.command {
    // Buffer the output, as stdout is line buffered
    // and some commands print millions of lines
    let mut output = BufWriter::new(io::stdout().lock());
    let result = run(Config { command }, &mut output)
      .and_then(|()| output.flush().map_err(Into::into));
    if let Err(error) = result {
      eprintln!("ERROR:\n{error}");
      process::exit(1);
    }
  }
}
