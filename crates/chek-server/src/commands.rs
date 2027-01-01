//! What the server's binary does besides serving, for the person running it:
//! `docker exec chek chek reset-password <name>` and the image's health check.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use chek_catalog::{Catalog, Role, UserChanges};

use crate::{auth, config};

const USAGE: &str = "\
The Chek library server.

Usage:
  chek-server                        Run the server
  chek-server reset-password <name>  Give an account a new password and sign it out everywhere
  chek-server healthcheck            Ask the running server whether it's healthy
  chek-server --version
  chek-server --help

In the Docker image the command is chek, such as:
  docker exec chek chek reset-password admin

Settings are CHEK_* environment variables:
https://docs.chek.page/self-hosting/configuration/
";

/// Runs the command in `args`, or returns `None` when there is none and the
/// server should start.
pub fn run(args: &[String]) -> Option<ExitCode> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] => return None,
        ["--help" | "-h" | "help"] => {
            print!("{USAGE}");
            return Some(ExitCode::SUCCESS);
        }
        ["--version" | "-V"] => {
            println!("chek-server {}", env!("CARGO_PKG_VERSION"));
            return Some(ExitCode::SUCCESS);
        }
        ["healthcheck"] => healthcheck(),
        ["reset-password", name @ ..] => reset_password(&name.join(" ")),
        _ => {
            eprint!("unknown command {:?}\n\n{USAGE}", args.join(" "));
            return Some(ExitCode::from(2));
        }
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    })
}

/// Gives an account a new random password, for an admin who lost theirs.
/// Whoever can run this can already read the database, so it asks for
/// nothing else. A running server needs no restart.
fn reset_password(name: &str) -> Result<(), Box<dyn std::error::Error>> {
    let database = config::data_dir()?.join("chek.db");
    // Opening would make an empty database, and hide a wrong CHEK_DATA_DIR.
    if !database.is_file() {
        return Err(format!(
            "there's no database at {}; set CHEK_DATA_DIR to the server's data folder",
            database.display()
        )
        .into());
    }
    let catalog = Catalog::open(&database)?;
    let Some(found) = catalog.user_by_name(name.trim())? else {
        let accounts: Vec<String> = catalog
            .users()?
            .into_iter()
            .map(|user| match user.role {
                Role::Admin => format!("{} (admin)", user.name),
                Role::Reader => user.name,
            })
            .collect();
        return Err(if accounts.is_empty() {
            "the server has no accounts yet; open /admin to create the first one".into()
        } else {
            format!(
                "give the name of an account: chek-server reset-password <name>\naccounts: {}",
                accounts.join(", ")
            )
            .into()
        });
    };
    let user = found.user;
    let mut password = auth::random_token();
    password.truncate(16);
    let hash = auth::hash_password_blocking(&password).map_err(|e| e.to_string())?;
    catalog.update_user(
        user.id,
        &UserChanges {
            password_hash: Some(&hash),
            ..UserChanges::default()
        },
    )?;
    catalog.delete_user_sessions(user.id, None)?;
    println!("New password for {}: {password}", user.name);
    println!("The account is signed out everywhere. Sign in with it, then change it in Settings.");
    Ok(())
}

/// Fails unless the server at `CHEK_BIND` answers `/health`.
#[tokio::main(flavor = "current_thread")]
async fn healthcheck() -> Result<(), Box<dyn std::error::Error>> {
    let address = reachable(config::bind()?);
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?
        .get(format!("http://{address}/health"))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("the server at {address} isn't healthy: {e}"))?;
    Ok(())
}

/// Where to reach a server listening on `bind` from the same machine: one
/// listening on every address is asked over loopback.
fn reachable(bind: SocketAddr) -> SocketAddr {
    let ip = match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, bind.port())
}
