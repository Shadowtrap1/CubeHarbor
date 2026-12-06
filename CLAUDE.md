# CubeHarbor

Kubernetes operator platform for Minecraft servers (Rust workspace + Helm chart). One CRD,
`MinecraftServer` (`cubeharbor.dev/v1alpha1`, short name `mcs`). The README is user docs (700
lines); read only the section you need via its headings.

## Commands

```sh
cargo test --workspace                                  # unit tests, no cluster needed
cargo clippy --workspace --all-targets -- -D warnings   # CI lint (make lint)
make crd                                                # regen CRD YAML after crd.rs/defaults.rs changes
make chart-lint                                         # helm lint + template
```

Test one crate while iterating: `cargo test -p cubeharbor-core` (packages are `cubeharbor-<dir>`,
except `crates/cli` which is `cubeharbor`).

## Where things live

| To change...                                  | Edit                                                    |
|-----------------------------------------------|---------------------------------------------------------|
| CRD fields, spec/status types, port constants | `crates/core/src/crd.rs` → then `make crd`              |
| Defaults (images, timeouts, sizes)            | `crates/core/src/defaults.rs` → then `make crd`         |
| Version/loader/modpack resolution             | `crates/core/src/sources/` (`resolve.rs` is the entry)  |
| Operator → installer handoff (JSON plan)      | `crates/core/src/plan.rs`                               |
| Fleet YAML ("compose") parsing                | `crates/core/src/compose.rs`                            |
| Servers outside the cluster                   | `crates/core/src/external.rs`                           |
| Reconcile loop, status, phases                | `crates/operator/src/reconcile.rs` (`reconcile_inner`)  |
| Generated k8s objects (StatefulSet, Service…) | `crates/operator/src/resources.rs`                      |
| Public port allocation (voice, Bedrock)       | `crates/operator/src/ports.rs`                          |
| Cloudflare dynamic DNS                        | `crates/operator/src/dns.rs`                            |
| Operator env/config                           | `crates/operator/src/config.rs`                         |
| Hostname routing / L4 forwarding              | `crates/gateway/src/{minecraft,forward}.rs`             |
| Install steps in the init container           | `crates/installer/src/` (`main.rs` orders the steps)    |
| server.properties, EULA, ops, whitelist       | `crates/installer/src/config.rs`                        |
| JVM sizing / process supervision (PID 1)      | `crates/runner/src/main.rs`                             |
| Dashboard routes / HTML / JSON API            | `crates/dashboard/src/{handlers,views,api}.rs`          |
| Dashboard users, roles, tokens                | `crates/dashboard/src/users.rs`                         |
| Dashboard CSS/JS                              | `crates/dashboard/assets/`                              |
| Helm templates / values                       | `charts/cubeharbor/templates/`, `values.yaml`           |
| CI                                            | `.gitea/workflows/` (primary), `.github/workflows/`     |

Data flow: dashboard/compose/kubectl create `MinecraftServer` → operator resolves versions
(`sources`), writes an `InstallPlan` ConfigMap and a StatefulSet → `installer` init container
prepares `/data` from the plan → `runner` starts the server → `gateway` routes players by
hostname on 25565 and forwards allocated extra ports.

## Rules

- CRD changes: run `make crd` and commit `charts/cubeharbor/crds/minecraftservers.yaml`; CI
  fails when it's stale. The CEL name rule in `crd.rs` must stay in sync with `check_server_name`.
- New chart values get a `# --` doc comment in `values.yaml`; new site options go in
  `examples/site.yaml`.
- Add a line under "Unreleased" in `CHANGELOG.md` for user-visible changes.
- Edition 2024, MSRV 1.88 (let-chains are fine). Errors use `anyhow`; the operator wraps them
  in a `thiserror` type for the controller.
- Keep logic unit-testable without a cluster; `dashboard/src/e2e_tests.rs` shows the fake-API pattern.
- The gateway is internet-facing and must not get write access to `MinecraftServer`s (see `operator/src/wake.rs`).

## Deployment target

Runs on the owner's k3s cluster (managed from the separate `kubes` repo). Game servers schedule
onto on-demand node kube-4 via nodeSelector + toleration `dedicated=on-demand`, storage class
`local-on-demand` (no Longhorn there). LB Services must use `externalTrafficPolicy: Cluster`.
