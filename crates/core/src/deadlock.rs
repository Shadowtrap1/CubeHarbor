//! The `DeadlockServer` custom resource: a Deadlock dedicated server.
//!
//! Valve ships no Linux server, so this runs Valve's Windows server under Wine, packaged by
//! Deadworks (<https://github.com/Deadworks-net/deadworks>). The game files (about 35 GB) are
//! downloaded on first start with a Steam account that owns Deadlock. Players connect over UDP
//! on a public port from the gateway's range, like voice chat ports of Minecraft servers.

use std::collections::BTreeMap;

use kube::{CustomResource, KubeSchema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::crd::{Phase, PortAllocation, PortRequest, Protocol};

#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, KubeSchema, PartialEq)]
#[kube(
    // Same rule as MinecraftServer; see `check_server_name`.
    validation = Rule::new("self.metadata.name.size() <= 52 && self.metadata.name.matches('^[a-z]([-a-z0-9]*[a-z0-9])?$')")
        .message("metadata.name must be a DNS-1035 label of at most 52 characters: lower-case letters, digits and '-', starting with a letter"),
    group = "cubeharbor.dev",
    version = "v1alpha1",
    kind = "DeadlockServer",
    namespaced,
    status = "DeadlockServerStatus",
    shortname = "dls",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Port","type":"integer","jsonPath":".status.allocations[0].publicPort"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct DeadlockServerSpec {
    /// Map to load (e.g. `dl_streets`). Defaults to the image's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<String>,

    /// Name shown in the server browser. Defaults to the resource name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,

    /// Secret in the same namespace whose keys become the server's environment:
    /// `STEAM_USERNAME` and `STEAM_PASSWORD` (a Steam account that owns Deadlock, used only to
    /// download the game files), and optionally `SERVER_PASSWORD` and `RCON_PASSWORD`.
    #[serde(default = "default_secret")]
    pub secret: String,

    /// Pin the public UDP port instead of taking the lowest free one in the gateway's range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_port: Option<u16>,

    /// Server image. Defaults to the Deadworks image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,

    /// Extra environment variables for the server (e.g. `AUTO_UPDATE`, `DEADWORKS_VERSION`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,

    #[serde(default)]
    pub resources: DeadlockResources,

    /// Merged over the operator-wide node selector.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_selector: BTreeMap<String, String>,

    /// Stop the server (scale to zero) but keep its volumes and port.
    #[serde(default)]
    pub paused: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeadlockResources {
    #[serde(default = "default_memory")]
    pub memory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    /// Volume for the game files (mounted at `/steam`).
    #[serde(default = "default_game_storage")]
    pub game_storage: String,
    /// Volume for per-server state (mounted at `/data`).
    #[serde(default = "default_data_storage")]
    pub data_storage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
}

fn default_secret() -> String {
    "deadlock".into()
}
fn default_memory() -> String {
    crate::defaults::DEADLOCK_MEMORY.into()
}
fn default_game_storage() -> String {
    crate::defaults::DEADLOCK_GAME_STORAGE.into()
}
fn default_data_storage() -> String {
    crate::defaults::DEADLOCK_DATA_STORAGE.into()
}

impl Default for DeadlockResources {
    fn default() -> Self {
        Self {
            memory: default_memory(),
            cpu: None,
            game_storage: default_game_storage(),
            data_storage: default_data_storage(),
            storage_class: None,
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeadlockServerStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// In-cluster service the gateway forwards to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The game port. The server listens on its public port, so `containerPort == publicPort`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allocations: Vec<PortAllocation>,
}

/// Name of the StatefulSet, Service and pod prefix. Prefixed so a Deadlock and a Minecraft
/// server with the same name can live in one namespace.
pub fn object_name(name: &str) -> String {
    format!("deadlock-{name}")
}

impl DeadlockServerSpec {
    pub fn port_requests(&self) -> Vec<PortRequest> {
        // The container port follows the allocated public port (see `DeadlockServerStatus`).
        vec![PortRequest { name: "game".into(), protocol: Protocol::Udp, container_port: 0, public_port: self.public_port }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_spec_gets_defaults() {
        let s: DeadlockServerSpec = serde_json::from_str("{}").unwrap();
        assert_eq!(s.secret, "deadlock");
        assert_eq!(s.resources, DeadlockResources::default());
        assert_eq!(s.port_requests()[0].protocol, Protocol::Udp);
    }
}
