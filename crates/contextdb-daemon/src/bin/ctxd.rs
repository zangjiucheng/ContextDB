//! `ctxd <dir> [--allow-fs <name>]... [--multi-user]`: one daemon per data
//! directory (ADR 0008). `--multi-user` lets the committed access document
//! map other uids (ADR 0017 §3); without it nobody but the store owner is
//! served, whatever the document says.
use contextdb_daemon::{
    ctxd_log,
    log::Stamp,
    server::{Daemon, Options, StartError},
};
use std::{path::PathBuf, process::ExitCode, time::SystemTime};

fn main() -> ExitCode {
    contextdb_proto::fsguard::private_umask();
    let mut args = std::env::args().skip(1);
    let mut dir = None;
    let mut options = Options::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--allow-fs" => match args.next() {
                Some(fs) => options.allow_fs.push(fs),
                None => return usage(),
            },
            "--multi-user" => options.multi_user = true,
            "-h" | "--help" => return usage(),
            "-V" | "--version" => {
                println!("ctxd {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            other if dir.is_none() => dir = Some(PathBuf::from(other)),
            _ => return usage(),
        }
    }
    let Some(dir) = dir else { return usage() };
    match Daemon::start(&dir, &options) {
        Ok(daemon) => {
            for s in &daemon.sockets {
                println!("{} listening {}", Stamp(SystemTime::now()), s.display());
            }
            daemon.wait();
            daemon.stop();
            ExitCode::SUCCESS
        }
        Err(StartError::Store(contextdb_store::StoreError::MigrationIncomplete { step })) => {
            ctxd_log!(
                "ctxd: {} is mid-migration (MigrationIncomplete {{ step: {step} }}); \
                 run `ctx migrate {}` again",
                dir.display(),
                dir.display()
            );
            ExitCode::from(2)
        }
        Err(StartError::Config(reason)) => {
            ctxd_log!("ctxd: {reason}");
            ExitCode::from(2)
        }
        Err(StartError::Locked) => {
            ctxd_log!("ctxd: another ctxd already serves {}", dir.display());
            ExitCode::from(3)
        }
        Err(e) => {
            ctxd_log!("ctxd: {e:?}");
            ExitCode::from(2)
        }
    }
}
fn usage() -> ExitCode {
    eprintln!("usage: ctxd <dir> [--allow-fs <name>]... [--multi-user]");
    ExitCode::from(2)
}
