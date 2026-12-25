//! airsand — AirSane-compatible eSCL/AirScan scanner daemon.
//!
//! M1 skeleton: backend detection, device listing and the option model.
//! HTTP/eSCL and mDNS land in M2-M5.

use airsane_sane::SaneWorker;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "airsand",
    version,
    about = "AirSane-compatible eSCL scanner daemon"
)]
struct Args {
    /// Print detected scanners, in the format `scanimage -L` uses, and exit
    #[arg(long)]
    list: bool,

    /// Print every option the backend exposes for one device and exit
    #[arg(long, value_name = "DEVICE")]
    dump_options: Option<String>,

    /// Include network (`net:`) devices in --list, like `scanimage -L`
    #[arg(long)]
    all_devices: bool,

    /// Listen port (C++ default: 8090)
    #[arg(long, default_value_t = 8090)]
    listen_port: u16,
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();

    let Some(backend) = airsane_sane::version() else {
        eprintln!("airsand: {}", airsane_sane::backend_error().unwrap());
        std::process::exit(1);
    };

    let code = if args.list {
        list(backend, !args.all_devices)
    } else if let Some(device) = &args.dump_options {
        dump_options(device)
    } else {
        tracing::info!(
            %backend,
            port = args.listen_port,
            "airsand starting (HTTP/eSCL lands in M2)"
        );
        eprintln!("airsand: the HTTP server is not implemented yet (milestone M2)");
        2
    };
    std::process::exit(code);
}

fn list(backend: &str, local_only: bool) -> i32 {
    match airsane_sane::enumerate(local_only) {
        Ok(devices) => {
            // Same shape as `scanimage -L` so the two can be compared directly.
            for d in &devices {
                println!("device `{}' is a {} {} scanner", d.name, d.vendor, d.model);
            }
            if devices.is_empty() {
                eprintln!("airsand: backend {backend} reported no scanners");
            }
            0
        }
        Err(status) => {
            eprintln!(
                "airsand: {} ({})",
                airsane_sane::status_text(status),
                backend
            );
            1
        }
    }
}

fn dump_options(device: &str) -> i32 {
    match SaneWorker::start(device) {
        Ok(worker) => {
            print!("{}", worker.help().unwrap_or_default());
            worker.shutdown();
            0
        }
        Err(e) => {
            eprintln!("airsand: cannot open {device}: {e}");
            1
        }
    }
}
