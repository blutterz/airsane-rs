//! airsand — AirSane-compatible eSCL/AirScan scanner daemon.
//!
//! M0 skeleton: reports which SANE backend was resolved and lists devices.
//! HTTP/eSCL, jobs, and mDNS land in M2-M5.

use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "airsand", version, about = "AirSane-compatible eSCL scanner daemon")]
struct Args {
    /// Print detected scanners and exit
    #[arg(long)]
    list: bool,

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

    if !airsane_sane::backend_available() {
        eprintln!("airsand: {}", airsane_sane::backend_error().unwrap());
        std::process::exit(1);
    }

    if args.list {
        println!("backend available; device enumeration arrives with M1");
        return;
    }

    tracing::info!(port = args.listen_port, "airsand starting (HTTP/eSCL lands in M2)");
    eprintln!("earsand: the HTTP server is not implemented yet (milestone M2)");
    std::process::exit(2);
}
