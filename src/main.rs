use clap::Parser;
use kunten::cli::{run, Cli};

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("エラー: {error:#}");
            std::process::exit(1);
        }
    }
}
