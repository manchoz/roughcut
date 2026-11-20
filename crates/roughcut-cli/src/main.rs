use clap::Parser;
use roughcut_core::config::ConfigStore;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "roughcut",
    version,
    about = "Rough/Cut multitrack finalizer & analog bus processor"
)]
struct Cli {
    /// Override configuration directory (defaults to OS config path or ROUGHCUT_CONFIG_DIR)
    #[arg(long, value_name = "DIR")]
    config_dir: Option<PathBuf>,

    /// Initialize default config.toml, setups/, and flavors/ directories
    #[arg(long)]
    init_config: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let store = match ConfigStore::resolve(cli.config_dir.as_deref()) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if cli.init_config {
        match store.init() {
            Ok(path) => {
                println!("Initialized Rough/Cut config at {}", path.display());
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    match store.load_global() {
        Ok(cfg) => {
            println!(
                "Rough/Cut CLI ready (config: {}, default flavor: {})",
                store.config_file_path().display(),
                cfg.defaults.flavor
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
