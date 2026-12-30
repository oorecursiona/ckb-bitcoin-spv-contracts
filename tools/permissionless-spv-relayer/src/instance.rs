//! The parameters which are saved in the data directory. The state isn't saved, it's always restored
//! from the CKB chain.

use std::{
    fs::{create_dir_all, File},
    io::Write,
    path::Path,
};

use anyhow::{Context as _, Result};
use ckb_jsonrpc_types as json;
use ckb_types::{
    core::ScriptHashType,
    packed::{CellDep, Script},
    prelude::*,
    H256,
};
use permissionless_spv_core::{Hash, Rules, SpvTypeArgs, MODE_SNAPSHOT, MODE_STATE};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::wallet::code_dep;

/// The code is always referenced by its data hash.
pub const HASH_TYPE: ScriptHashType = ScriptHashType::Data1;

#[derive(Clone, Serialize, Deserialize)]
pub struct Code {
    pub out_point: json::OutPoint,
    pub data_hash: H256,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Deployment {
    pub permissionless_lock: Code,
    pub permissionless_spv_type: Code,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Instance {
    pub deployment: Deployment,
    pub uid: H256,
    /// The encoded `Rules`.
    pub rules: json::JsonBytes,
}

impl Code {
    pub fn dep(&self) -> CellDep {
        code_dep(self.out_point.clone().into())
    }

    fn script(&self, args: &[u8]) -> Script {
        Script::new_builder()
            .code_hash(self.data_hash.pack())
            .hash_type(HASH_TYPE.into())
            .args(args.pack())
            .build()
    }
}

impl Instance {
    pub fn new(deployment: Deployment, uid: Hash, rules: &Rules) -> Self {
        Self {
            deployment,
            uid: uid.into(),
            rules: json::JsonBytes::from_vec(rules.to_bytes().to_vec()),
        }
    }

    pub fn rules(&self) -> Result<Rules> {
        Rules::from_slice(self.rules.as_bytes())
            .map_err(|err| anyhow::anyhow!("the rules are malformed: {err:?}"))
    }

    fn type_script(&self, mode: u8) -> Result<Script> {
        let args = SpvTypeArgs {
            mode,
            uid: self.uid.0,
            rules_hash: self.rules()?.hash(),
        };
        let code = &self.deployment.permissionless_spv_type;
        Ok(code.script(&args.to_bytes()))
    }

    pub fn state_type(&self) -> Result<Script> {
        self.type_script(MODE_STATE)
    }

    pub fn snapshot_type(&self) -> Result<Script> {
        self.type_script(MODE_SNAPSHOT)
    }

    pub fn lock(&self) -> Result<Script> {
        let state_id = self.state_type()?.calc_script_hash();
        Ok(self
            .deployment
            .permissionless_lock
            .script(state_id.as_slice()))
    }
}

pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(file).with_context(|| format!("parse {}", path.display()))
}

/// Never overwrites a file, since it can't be restored from the chain.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(dir) = path.parent() {
        create_dir_all(dir)?;
    }
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    writeln!(file, "{}", serde_json::to_string_pretty(value)?)?;
    Ok(())
}
