//! Minecraft servers that run outside the cluster (a Docker container, another machine) but are
//! reached through the gateway like any other server: their hostnames are routed on 25565 and
//! their extra ports (voice chat, Bedrock) are forwarded on fixed public ports.
//!
//! The list comes from the chart's `gateway.externalServers`, as JSON in `EXTERNAL_SERVERS`. The
//! gateway routes and forwards with it; the operator publishes the ports on the gateway ports
//! Service and keeps them out of the allocation pool.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::crd::{Protocol, normalize_host};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalServer {
    pub name: String,
    pub hostnames: Vec<String>,
    /// `host:port` of the server's Minecraft port.
    pub address: String,
    /// Send a PROXY v2 header so the server sees players' real addresses (needs
    /// `proxy-protocol` support on the server, e.g. Velocity or a Paper/Fabric mod).
    pub proxy_protocol: bool,
    pub ports: Vec<ExternalPort>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalPort {
    pub name: String,
    pub protocol: Protocol,
    /// Port the gateway listens on.
    pub public_port: u16,
    /// `host:port` it forwards to.
    pub target: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawServer {
    name: String,
    #[serde(default)]
    hostnames: Vec<String>,
    address: String,
    #[serde(default)]
    proxy_protocol: bool,
    #[serde(default)]
    ports: Vec<RawPort>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPort {
    name: String,
    #[serde(default = "default_protocol")]
    protocol: String,
    port: u16,
    /// Defaults to the address' host with the same port.
    #[serde(default)]
    target: Option<String>,
}

fn default_protocol() -> String {
    "TCP".into()
}

/// Host part of a `host:port` (`[v6]:port` too), or None when there's no numeric port.
fn split_host_port(addr: &str) -> Option<(&str, u16)> {
    let (host, port) = addr.rsplit_once(':')?;
    let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
    (!host.is_empty()).then_some((host, port))
}

/// Parse and check `EXTERNAL_SERVERS`. Empty input means no external servers.
pub fn parse(json: &str) -> Result<Vec<ExternalServer>> {
    if json.trim().is_empty() {
        return Ok(vec![]);
    }
    let raw: Vec<RawServer> =
        serde_json::from_str(json).map_err(|e| anyhow::anyhow!("EXTERNAL_SERVERS: {e}"))?;
    let mut hosts: HashMap<String, String> = HashMap::new();
    let mut ports: HashMap<(u16, Protocol), String> = HashMap::new();
    let mut out = vec![];
    for r in raw {
        let name = r.name.trim().to_string();
        if name.is_empty() {
            bail!("external server without a name");
        }
        if out.iter().any(|s: &ExternalServer| s.name == name) {
            bail!("external server `{name}` is listed twice");
        }
        let Some((host, _)) = split_host_port(r.address.trim()) else {
            bail!(
                "external server `{name}`: address `{}` must be host:port",
                r.address
            );
        };
        let host = host.to_string();
        let mut hostnames = vec![];
        for h in &r.hostnames {
            let h = normalize_host(h);
            if h.is_empty() || h.contains('*') {
                bail!(
                    "external server `{name}`: hostname `{h}` must be a plain name (no wildcards)"
                );
            }
            if let Some(other) = hosts.insert(h.clone(), name.clone()) {
                bail!("hostname `{h}` is claimed by external servers `{other}` and `{name}`");
            }
            hostnames.push(h);
        }
        if hostnames.is_empty() {
            bail!("external server `{name}` needs at least one hostname");
        }
        let mut server_ports = vec![];
        for p in r.ports {
            let protocol = match p.protocol.to_ascii_uppercase().as_str() {
                "TCP" => Protocol::Tcp,
                "UDP" => Protocol::Udp,
                other => bail!(
                    "external server `{name}` port `{}`: protocol `{other}` is not TCP or UDP",
                    p.name
                ),
            };
            if p.port == 0 {
                bail!(
                    "external server `{name}` port `{}`: port must be 1-65535",
                    p.name
                );
            }
            let target = match p.target {
                Some(t) => t.trim().to_string(),
                None if host.contains(':') && !host.starts_with('[') => {
                    format!("[{host}]:{}", p.port)
                }
                None => format!("{host}:{}", p.port),
            };
            if split_host_port(&target).is_none() {
                bail!(
                    "external server `{name}` port `{}`: target `{target}` must be host:port",
                    p.name
                );
            }
            if let Some(other) = ports.insert((p.port, protocol), name.clone()) {
                bail!(
                    "public port {}/{} is used by external servers `{other}` and `{name}`",
                    p.port,
                    protocol.as_str()
                );
            }
            server_ports.push(ExternalPort {
                name: p.name,
                protocol,
                public_port: p.port,
                target,
            });
        }
        out.push(ExternalServer {
            name,
            hostnames,
            address: r.address.trim().to_string(),
            proxy_protocol: r.proxy_protocol,
            ports: server_ports,
        });
    }
    Ok(out)
}

/// Public ports the external servers occupy, keyed by (port, protocol) -> `external/<name>`.
pub fn used_ports(servers: &[ExternalServer]) -> BTreeMap<(u16, Protocol), String> {
    servers
        .iter()
        .flat_map(|s| {
            s.ports
                .iter()
                .map(move |p| ((p.public_port, p.protocol), format!("external/{}", s.name)))
        })
        .collect()
}

/// The external server for a hostname, if any.
pub fn route<'a>(servers: &'a [ExternalServer], host: &str) -> Option<&'a ExternalServer> {
    servers
        .iter()
        .find(|s| s.hostnames.iter().any(|h| h == host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_defaults_targets() {
        let s = parse(
            r#"[{"name":"survival","hostnames":["Minecraft.Example.com."],"address":"192.168.1.50:25565",
                "ports":[{"name":"voice","protocol":"udp","port":24454},
                         {"name":"map","port":8100,"target":"192.168.1.50:8123"}]}]"#,
        )
        .unwrap();
        assert_eq!(s[0].hostnames, ["minecraft.example.com"]);
        assert_eq!(s[0].ports[0].protocol, Protocol::Udp);
        assert_eq!(s[0].ports[0].target, "192.168.1.50:24454");
        assert_eq!(s[0].ports[1].protocol, Protocol::Tcp);
        assert_eq!(s[0].ports[1].target, "192.168.1.50:8123");
        assert!(!s[0].proxy_protocol);
        assert_eq!(route(&s, "minecraft.example.com").unwrap().name, "survival");
        assert!(route(&s, "other.example.com").is_none());
        assert_eq!(
            used_ports(&s).get(&(24454, Protocol::Udp)).unwrap(),
            "external/survival"
        );
        assert!(parse("").unwrap().is_empty());
        assert!(parse("[]").unwrap().is_empty());
    }

    #[test]
    fn rejects_bad_config() {
        let bad = [
            r#"[{"name":"a","hostnames":["a.test"],"address":"10.0.0.1"}]"#,
            r#"[{"name":"a","hostnames":[],"address":"10.0.0.1:25565"}]"#,
            r#"[{"name":"a","hostnames":["*.test"],"address":"10.0.0.1:25565"}]"#,
            r#"[{"name":"a","hostnames":["a.test"],"address":"10.0.0.1:25565"},{"name":"b","hostnames":["a.test"],"address":"10.0.0.2:25565"}]"#,
            r#"[{"name":"a","hostnames":["a.test"],"address":"10.0.0.1:25565","ports":[{"name":"v","protocol":"sctp","port":1}]}]"#,
            r#"[{"name":"a","hostnames":["a.test"],"address":"10.0.0.1:25565","ports":[{"name":"v","port":1},{"name":"w","port":1}]}]"#,
            r#"[{"name":"a","hostnames":["a.test"],"address":"10.0.0.1:25565","typo":true}]"#,
        ];
        for b in bad {
            assert!(parse(b).is_err(), "{b}");
        }
        // Same port on different protocols is fine.
        assert!(parse(r#"[{"name":"a","hostnames":["a.test"],"address":"h:1","ports":[{"name":"v","port":5},{"name":"w","protocol":"UDP","port":5}]}]"#).is_ok());
    }
}
