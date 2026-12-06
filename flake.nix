{
  description = "CubeHarbor development environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
              # claude-code is unfree.
              config.allowUnfreePredicate = pkg: nixpkgs.lib.getName pkg == "claude-code";
            }
          )
        );

      # Everything except the Rust toolchain, shared by both shells.
      tools =
        pkgs: with pkgs; [
          # Native deps: aws-lc-sys (rustls via kube) builds C with cmake.
          cmake
          pkg-config

          # make crd / chart-lint / local images / e2e
          gnumake
          kubernetes-helm
          kubectl
          kind
          docker-buildx
          yq-go

          # git hosting (GitHub + Gitea)
          git
          gh
          tea

          # Claude Code and the tools it shells out to
          claude-code
          ripgrep
          fd
          jq
        ];

      shell =
        pkgs: rust:
        pkgs.mkShell {
          packages = [ rust ] ++ tools pkgs;
          RUST_SRC_PATH = "${rust}/lib/rustlib/src/rust/library";
        };
    in
    {
      devShells = forAllSystems (pkgs: {
        # Latest stable, like CI (dtolnay/rust-toolchain@stable).
        default = shell pkgs (
          pkgs.rust-bin.stable.latest.default.override {
            extensions = [
              "clippy"
              "rustfmt"
              "rust-analyzer"
              "rust-src"
            ];
          }
        );
        # `nix develop .#msrv`: check the workspace still builds on rust-version (Cargo.toml).
        msrv = shell pkgs (pkgs.rust-bin.stable."1.88.0".minimal.override { extensions = [ "clippy" ]; });
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-rfc-style);
    };
}
