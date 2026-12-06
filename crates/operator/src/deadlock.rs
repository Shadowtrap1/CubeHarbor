//! Reconcile `DeadlockServer` resources: a public UDP port from the shared range, a Service the
//! gateway forwards to, and a StatefulSet running the Deadworks image.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use cubeharbor_core::crd::Phase;
use cubeharbor_core::deadlock::{DeadlockServer, DeadlockServerStatus, object_name};
use cubeharbor_core::{MinecraftServer, defaults, labels};
use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::{Pod, Service};
use kube::api::{Api, ListParams, Patch, PatchParams};
use kube::runtime::controller::Action;
use kube::{Client, Resource, ResourceExt};
use serde_json::{Value, json};

use crate::config::Config;
use crate::ports::{self, Used};
use crate::reconcile::{Ctx, Error, ensure_ours, pod_phase};

/// Pod label selecting a Deadlock server's pod. Separate from Minecraft's `SERVER` label so the
/// Minecraft-only watchers (wake, sleep, players) never see Deadlock pods.
pub const SERVER_LABEL: &str = "cubeharbor.dev/deadlock-server";

/// All DeadlockServers in the cluster. Empty when the CRD isn't installed yet (Helm doesn't
/// update CRDs on upgrade), so Minecraft servers keep working until it is applied.
pub async fn list_all(client: &Client) -> Result<Vec<DeadlockServer>> {
    match Api::<DeadlockServer>::all(client.clone()).list(&ListParams::default()).await {
        Ok(list) => Ok(list.items),
        Err(kube::Error::Api(s)) if s.is_not_found() => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

pub async fn reconcile(dls: Arc<DeadlockServer>, ctx: Arc<Ctx>) -> Result<Action, Error> {
    let ns = dls.namespace().context("DeadlockServer must be namespaced")?;
    let name = dls.name_any();
    let api: Api<DeadlockServer> = Api::namespaced(ctx.client.clone(), &ns);
    let mut status = dls.status.clone().unwrap_or_default();
    status.observed_generation = dls.metadata.generation;
    status.service = Some(format!("{}.{ns}.svc", object_name(&name)));

    let action = match reconcile_inner(&dls, &ctx, &ns, &mut status).await {
        Ok(()) => Action::requeue(Duration::from_secs(if status.phase == Phase::Running { 300 } else { 30 })),
        Err(e) => {
            tracing::warn!("{ns}/{name} (Deadlock): {e:#}");
            status.phase = Phase::Error;
            status.message = Some(format!("{e:#}"));
            Action::requeue(Duration::from_secs(60))
        }
    };
    let patch = json!({ "status": status_value(&status)? });
    api.patch_status(&name, &PatchParams::default(), &Patch::Merge(&patch)).await.map_err(anyhow::Error::from)?;
    ctx.gateway_sync.notify_one();
    Ok(action)
}

/// The status with cleared optional fields as explicit nulls, so a merge patch removes them.
fn status_value(status: &DeadlockServerStatus) -> Result<Value> {
    let mut v = serde_json::to_value(status)?;
    for key in ["message", "service", "allocations"] {
        v.as_object_mut().expect("status is an object").entry(key).or_insert(Value::Null);
    }
    Ok(v)
}

async fn reconcile_inner(dls: &DeadlockServer, ctx: &Ctx, ns: &str, status: &mut DeadlockServerStatus) -> Result<()> {
    let client = &ctx.client;
    let cfg = &ctx.cfg;
    let name = dls.name_any();
    cubeharbor_core::crd::check_server_name(&name).map_err(anyhow::Error::msg)?;
    let pp = PatchParams::apply(labels::FIELD_MANAGER).force();

    // 1. The public game port, under the same lock and pool as Minecraft servers' extra ports.
    {
        let _guard = ctx.alloc_lock.lock().await;
        let mut used: Used = cubeharbor_core::external::used_ports(&cfg.external).into_iter().collect();
        let uid = dls.uid().unwrap_or_default();
        let minecraft = Api::<MinecraftServer>::all(client.clone()).list(&ListParams::default()).await?;
        ports::add_used(&mut used, &minecraft.items, &uid);
        ports::add_used(&mut used, &list_all(client).await?, &uid);
        status.allocations =
            ports::allocate(&name, &dls.spec.port_requests(), &status.allocations, &used, cfg.port_range())?;
        // The server listens on its public port, so the port it reports to Steam is reachable.
        for a in &mut status.allocations {
            a.container_port = a.public_port;
        }
        Api::<DeadlockServer>::namespaced(client.clone(), ns)
            .patch_status(&name, &PatchParams::default(), &Patch::Merge(json!({ "status": { "allocations": status.allocations } })))
            .await?;
    }
    let port = status.allocations.first().context("no game port allocated")?.public_port;
    let obj = object_name(&name);

    // 2. Service the gateway forwards to.
    let svc_api = Api::<Service>::namespaced(client.clone(), ns);
    ensure_ours(&svc_api, &obj, dls).await?;
    svc_api.patch(&obj, &pp, &Patch::Apply(&service(dls, port)?)).await?;

    // 3. The server.
    let sts_api = Api::<StatefulSet>::namespaced(client.clone(), ns);
    ensure_ours(&sts_api, &obj, dls).await?;
    sts_api.patch(&obj, &pp, &Patch::Apply(&statefulset(dls, port, cfg)?)).await?;

    // 4. Phase from the pod.
    (status.phase, status.message) = if dls.spec.paused {
        (Phase::Stopped, None)
    } else {
        let pod = Api::<Pod>::namespaced(client.clone(), ns).get_opt(&format!("{obj}-0")).await?;
        pod_phase(pod.as_ref())
    };
    Ok(())
}

fn labels_for(dls: &DeadlockServer) -> Value {
    json!({
        SERVER_LABEL: dls.name_any(),
        labels::MANAGED_BY: labels::MANAGER,
        "app.kubernetes.io/name": "deadlock",
        "app.kubernetes.io/instance": dls.name_any(),
    })
}

fn meta(dls: &DeadlockServer) -> Value {
    json!({
        "name": object_name(&dls.name_any()),
        "namespace": dls.namespace(),
        "labels": labels_for(dls),
        "ownerReferences": [dls.controller_owner_ref(&())],
    })
}

pub fn service(dls: &DeadlockServer, port: u16) -> Result<Service> {
    Ok(serde_json::from_value(json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": meta(dls),
        "spec": {
            "type": "ClusterIP",
            "selector": { SERVER_LABEL: dls.name_any() },
            "ports": [{ "name": "game", "port": port, "targetPort": port, "protocol": "UDP" }],
        },
    }))?)
}

pub fn statefulset(dls: &DeadlockServer, port: u16, cfg: &Config) -> Result<StatefulSet> {
    let spec = &dls.spec;
    let name = dls.name_any();
    let mut env = vec![json!({ "name": "SERVER_PORT", "value": port.to_string() })];
    env.push(json!({ "name": "SERVER_NAME", "value": spec.server_name.clone().unwrap_or_else(|| name.clone()) }));
    if let Some(map) = &spec.map {
        env.push(json!({ "name": "SERVER_MAP", "value": map }));
    }
    // User-set variables last; the built-in ones above are skipped when the user sets them.
    env.retain(|e| !spec.env.contains_key(e["name"].as_str().unwrap_or_default()));
    env.extend(spec.env.iter().map(|(k, v)| json!({ "name": k, "value": v })));

    let mut resources = json!({ "limits": { "memory": spec.resources.memory }, "requests": { "memory": spec.resources.memory } });
    if let Some(cpu) = &spec.resources.cpu {
        resources["requests"]["cpu"] = json!(cpu);
    }
    let storage_class = spec.resources.storage_class.clone().or(cfg.default_storage_class.clone());
    let claim = |claim: &str, size: &str| {
        let mut pvc = json!({ "accessModes": ["ReadWriteOnce"], "resources": { "requests": { "storage": size } } });
        if let Some(sc) = &storage_class {
            pvc["storageClassName"] = json!(sc);
        }
        json!({ "metadata": { "name": claim }, "spec": pvc })
    };

    let pod_defaults = &cfg.server_pod;
    let mut node_selector = pod_defaults.node_selector.clone();
    node_selector.extend(spec.node_selector.clone());
    let mut pod = json!({
        "nodeSelector": node_selector,
        "containers": [{
            "name": "server",
            "image": spec.image.as_deref().unwrap_or(defaults::DEADLOCK_IMAGE),
            "env": env,
            // Steam login for the game download; a missing Secret shows up as the phase message.
            "envFrom": [{ "secretRef": { "name": spec.secret } }],
            "ports": [{ "name": "game", "containerPort": port, "protocol": "UDP" }],
            "resources": resources,
            "volumeMounts": [
                { "name": "steam", "mountPath": "/steam" },
                { "name": "data", "mountPath": "/data" },
            ],
        }],
    });
    if !pod_defaults.image_pull_secrets.is_empty() {
        pod["imagePullSecrets"] = json!(pod_defaults.image_pull_secrets);
    }
    if !pod_defaults.tolerations.is_empty() {
        pod["tolerations"] = json!(pod_defaults.tolerations);
    }
    if let Some(a) = &pod_defaults.affinity {
        pod["affinity"] = a.clone();
    }

    Ok(serde_json::from_value(json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": meta(dls),
        "spec": {
            "replicas": if spec.paused { 0 } else { 1 },
            "serviceName": object_name(&name),
            "selector": { "matchLabels": { SERVER_LABEL: name } },
            "template": { "metadata": { "labels": labels_for(dls) }, "spec": pod },
            "volumeClaimTemplates": [
                claim("steam", &spec.resources.game_storage),
                claim("data", &spec.resources.data_storage),
            ],
        },
    }))?)
}

pub fn error_policy(_dls: Arc<DeadlockServer>, err: &Error, _ctx: Arc<Ctx>) -> Action {
    tracing::warn!("Deadlock reconcile error: {err}");
    Action::requeue(Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn server(spec: serde_json::Value) -> DeadlockServer {
        let mut d = DeadlockServer::new("arena", serde_json::from_value(spec).unwrap());
        d.metadata.namespace = Some("games".into());
        d.metadata.uid = Some("u1".into());
        d
    }

    #[test]
    fn statefulset_listens_on_public_port_with_steam_secret() {
        let cfg = Config::parse_from(["op"]);
        let sts = serde_json::to_value(statefulset(&server(json!({ "map": "dl_streets" })), 25610, &cfg).unwrap()).unwrap();
        assert_eq!(sts["metadata"]["name"], "deadlock-arena");
        let c = &sts["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["ports"][0]["containerPort"], 25610);
        assert_eq!(c["envFrom"][0]["secretRef"]["name"], "deadlock");
        let env: Vec<_> = c["env"].as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap(), e["value"].as_str().unwrap())).collect();
        assert_eq!(env, vec![("SERVER_PORT", "25610"), ("SERVER_NAME", "arena"), ("SERVER_MAP", "dl_streets")]);
        assert_eq!(sts["spec"]["replicas"], 1);
    }

    #[test]
    fn user_env_overrides_builtin() {
        let sts = statefulset(&server(json!({ "env": { "SERVER_NAME": "Mine" }, "paused": true })), 25610, &Config::parse_from(["op"])).unwrap();
        let sts = serde_json::to_value(sts).unwrap();
        let env = sts["spec"]["template"]["spec"]["containers"][0]["env"].as_array().unwrap().clone();
        assert_eq!(env.iter().filter(|e| e["name"] == "SERVER_NAME").count(), 1);
        assert!(env.contains(&json!({ "name": "SERVER_NAME", "value": "Mine" })));
        assert_eq!(sts["spec"]["replicas"], 0);
    }

    #[test]
    fn service_is_udp_on_public_port() {
        let svc = serde_json::to_value(service(&server(json!({})), 25611).unwrap()).unwrap();
        assert_eq!(svc["spec"]["ports"][0], json!({ "name": "game", "port": 25611, "targetPort": 25611, "protocol": "UDP" }));
        assert_eq!(svc["spec"]["selector"][SERVER_LABEL], "arena");
    }

    #[test]
    fn cleared_status_fields_are_nulled() {
        let v = status_value(&DeadlockServerStatus::default()).unwrap();
        assert_eq!(v["message"], Value::Null);
        assert!(v.as_object().unwrap().contains_key("allocations"));
    }
}
