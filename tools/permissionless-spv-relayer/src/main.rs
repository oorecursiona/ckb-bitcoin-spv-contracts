//! A minimal relayer to test the permissionless Bitcoin SPV contracts with real nodes.

mod bitcoin;
mod ckb;
mod commands;
mod instance;
mod rpc;
mod state;
#[cfg(test)]
mod tests;
mod wallet;

use std::{fs, path::PathBuf, time::Duration};

use anyhow::{ensure, Context as _, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use permissionless_spv_core::Network;
use reqwest::Url;
use secp256k1::SecretKey;

use crate::{
    bitcoin::{Bitcoin, Esplora, Node},
    ckb::Ckb,
    commands::{Params, Relayer, MAX_HEADERS},
    instance::{load, save, Deployment, Instance},
    rpc::{get, Http},
    wallet::Wallet,
};

#[derive(Parser)]
#[command(about, version)]
struct Cli {
    /// Where to save the out points of the contracts and the parameters of the instance.
    #[arg(long, env = "RELAYER_DATA_DIR", default_value = "relayer-data")]
    data_dir: PathBuf,
    /// The node has to enable the module `Indexer`.
    #[arg(long, env = "CKB_RPC", default_value = "http://127.0.0.1:8114")]
    ckb_rpc: Url,
    /// A file which contains the private key, in hex, to pay for transactions.
    #[arg(long, env = "CKB_KEY_FILE")]
    ckb_key_file: PathBuf,
    /// In shannons per 1000 bytes.
    #[arg(long, default_value_t = 1000)]
    fee_rate: u64,
    /// How many seconds to wait until a transaction is committed.
    #[arg(long, default_value_t = 600)]
    commit_timeout: u64,
    /// How many seconds to wait until the indexer reaches the block of a committed transaction.
    #[arg(long, default_value_t = 120)]
    indexer_timeout: u64,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct BitcoinArgs {
    #[arg(long, env = "BTC_RPC", default_value = "http://127.0.0.1:18443")]
    btc_rpc: Url,
    /// A file which contains `username:password`, such as the cookie file of Bitcoin Core.
    #[arg(long, env = "BTC_AUTH_FILE")]
    btc_auth_file: Option<PathBuf>,
    /// Use the HTTP API of Esplora rather than a node, such as `https://mempool.space/testnet4/api`.
    #[arg(long, env = "BTC_ESPLORA")]
    btc_esplora: Option<Url>,
}

#[derive(Args)]
struct HeadersArgs {
    #[command(flatten)]
    bitcoin: BitcoinArgs,
    /// How many headers could be submitted in a transaction.
    #[arg(long, default_value_t = MAX_HEADERS, value_parser = clap::value_parser!(u32).range(1..))]
    max_headers: u32,
}

#[derive(Clone, Copy, ValueEnum)]
enum BitcoinNetwork {
    Mainnet,
    Signet,
    Regtest,
    Testnet4,
}

#[derive(Subcommand)]
enum Command {
    /// Deploy both contracts.
    Deploy {
        #[arg(long)]
        lock: PathBuf,
        #[arg(long = "type")]
        type_: PathBuf,
    },
    /// Create an instance.
    Create {
        #[command(flatten)]
        bitcoin: BitcoinArgs,
        #[arg(long, value_enum)]
        network: BitcoinNetwork,
        /// The height of the checkpoint, this block has to be trusted.
        #[arg(long)]
        checkpoint: u32,
        /// How many CKB blocks a snapshot has to be kept.
        #[arg(long)]
        snapshot_retention: u32,
    },
    /// Show the state of the instance, and what to do next.
    Status(BitcoinArgs),
    /// Submit the headers after the tip.
    Append(HeadersArgs),
    /// Switch to the best chain of the Bitcoin node if the tip is not in it.
    Switch(HeadersArgs),
    /// Keep the instance up to date until the process is stopped.
    Follow {
        #[command(flatten)]
        headers: HeadersArgs,
        /// How many seconds to wait if there is nothing to do.
        #[arg(long, default_value_t = 30)]
        interval: u64,
    },
    /// Create a snapshot of the current state.
    CreateSnapshot,
    /// Destroy all snapshots which have been kept long enough.
    DestroySnapshots,
}

impl BitcoinArgs {
    fn client(&self) -> Result<Box<dyn Bitcoin>> {
        if let Some(url) = &self.btc_esplora {
            return Ok(Box::new(Esplora(Box::new(get(
                url.clone(),
                Duration::from_secs(1),
            )?))));
        }
        let auth = match &self.btc_auth_file {
            Some(path) => {
                let auth = read(path)?;
                let (username, password) = auth
                    .trim()
                    .split_once(':')
                    .with_context(|| format!("{} should be `username:password`", path.display()))?;
                Some((username.to_owned(), password.to_owned()))
            }
            None => None,
        };
        let http = Http::new(self.btc_rpc.clone(), auth)?;
        Ok(Box::new(Node(Box::new(http))))
    }
}

fn read(path: &PathBuf) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

fn read_key(path: &PathBuf) -> Result<SecretKey> {
    let key = read(path)?;
    let key = key.trim();
    // Don't show the content if it's invalid.
    hex::decode(key.strip_prefix("0x").unwrap_or(key))
        .ok()
        .and_then(|key| SecretKey::from_slice(&key).ok())
        .with_context(|| format!("{} is not a private key", path.display()))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let ckb = Ckb {
        transport: Box::new(Http::new(cli.ckb_rpc, None)?),
        poll_interval: Duration::from_secs(1),
        commit_timeout: Duration::from_secs(cli.commit_timeout),
        indexer_timeout: Duration::from_secs(cli.indexer_timeout),
    };
    ensure!(
        ckb.chain()? != "ckb",
        "the contracts have not been audited, don't use them on the mainnet of CKB"
    );
    let wallet = Wallet::new(
        read_key(&cli.ckb_key_file)?,
        ckb.sighash_dep_group()?,
        cli.fee_rate,
    );
    let relayer = Relayer { ckb, wallet };
    let deployment_path = cli.data_dir.join("deployment.json");
    let instance_path = cli.data_dir.join("instance.json");
    let check_not_exists = |path: &PathBuf| {
        ensure!(!path.exists(), "{} already exists", path.display());
        Ok(())
    };
    let instance = || load::<Instance>(&instance_path);

    match cli.command {
        Command::Deploy { lock, type_ } => {
            check_not_exists(&deployment_path)?;
            let code =
                |path: &PathBuf| fs::read(path).with_context(|| format!("read {}", path.display()));
            relayer.deploy(code(&lock)?.into(), code(&type_)?.into(), |deployment| {
                save(&deployment_path, deployment)
            })
        }
        Command::Create {
            bitcoin,
            network,
            checkpoint,
            snapshot_retention,
        } => {
            check_not_exists(&instance_path)?;
            let network = match network {
                BitcoinNetwork::Mainnet => Network::Mainnet,
                BitcoinNetwork::Signet => Network::Signet,
                BitcoinNetwork::Regtest => Network::Regtest,
                BitcoinNetwork::Testnet4 => Network::Testnet4,
            };
            let params = Params {
                network,
                checkpoint_height: checkpoint,
                snapshot_retention,
            };
            let deployment = load::<Deployment>(&deployment_path)?;
            relayer.create(
                bitcoin.client()?.as_ref(),
                deployment,
                &params,
                |instance| save(&instance_path, instance),
            )
        }
        Command::Status(bitcoin) => {
            let status = relayer.status(&instance()?, bitcoin.client()?.as_ref())?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        Command::Append(args) => relayer.append(
            &instance()?,
            args.bitcoin.client()?.as_ref(),
            args.max_headers,
        ),
        Command::Switch(args) => relayer.switch(
            &instance()?,
            args.bitcoin.client()?.as_ref(),
            args.max_headers,
        ),
        Command::Follow { headers, interval } => relayer.follow(
            &instance()?,
            headers.bitcoin.client()?.as_ref(),
            headers.max_headers,
            Duration::from_secs(interval),
        ),
        Command::CreateSnapshot => relayer.create_snapshot(&instance()?),
        Command::DestroySnapshots => relayer.destroy_snapshots(&instance()?),
    }
}
