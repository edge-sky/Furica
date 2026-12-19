//! Only the official index supplies executable artifacts. The UI selects an ID and version.
mod install;

use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, path::Path, time::Duration};

const INDEX: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const MAX_INDEX: u64 = 4 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Deserialize)]
struct Index {
    agents: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    name: String,
    description: String,
    version: String,
    distribution: Distribution,
}

#[derive(Deserialize)]
struct Distribution {
    #[serde(default)]
    binary: BTreeMap<String, Artifact>,
    npx: Option<Artifact>,
    uvx: Option<Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    archive: Option<String>,
    sha256: Option<String>,
    cmd: Option<String>,
    package: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl Entry {
    fn source(&self) -> Option<(&'static str, &Artifact)> {
        let d = &self.distribution;
        let platform = format!("darwin-{}", std::env::consts::ARCH);
        d.binary
            .get(&platform)
            .map(|b| ("binary", b))
            .or_else(|| d.npx.as_ref().map(|p| ("npx", p)))
            .or_else(|| d.uvx.as_ref().map(|p| ("uvx", p)))
    }

    fn listing(&self) -> Value {
        json!({"id": self.id, "name": self.name, "version": self.version,
            "description": self.description, "source": self.source().map(|s| s.0)})
    }
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .user_agent("Furica/ACP")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .build()?)
}

fn fetch(client: &Client) -> Result<Index> {
    let response = client
        .get(INDEX)
        .timeout(Duration::from_secs(20))
        .send()?
        .error_for_status()?;
    let index: Index = serde_json::from_reader(response.take(MAX_INDEX))?;
    if index.agents.is_empty() {
        return Err("ACP Registry 目录为空".into());
    }
    Ok(index)
}

pub(crate) fn list() -> Result<Value> {
    Ok(Value::Array(
        fetch(&client()?)?
            .agents
            .iter()
            .map(Entry::listing)
            .collect(),
    ))
}

pub(crate) fn connect(root: &Path, id: &str, version: &str) -> Result<Value> {
    let client = client()?;
    let index = fetch(&client)?;
    let entry = index
        .agents
        .iter()
        .find(|a| a.id == id && a.version == version)
        .ok_or("目录已变更，请刷新后重试")?;
    install::prepare(&client, root, entry)
}

#[cfg(test)]
mod tests;
