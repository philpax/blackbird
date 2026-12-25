{
  description = "blackbird — a subsonic music client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
    }:
    let
      # blackbird's system dependency (ALSA) is Linux-only, so we only expose
      # outputs for Linux systems.
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
      ];

      # System libraries needed to both build and run the blackbird TUI client.
      # They are linked at build time, so the packaged binary finds them through
      # its RPATH.
      systemDeps =
        pkgs: with pkgs; [
          alsa-lib.dev
          alsa-lib.out
        ];

      # Build the blackbird binary for a given nixpkgs instance. Factored out so
      # it can back both the per-system package outputs and the overlay.
      mkBlackbird =
        pkgs:
        let
          deps = systemDeps pkgs;
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "blackbird";
          version = "0.1.0";

          # In a flake, `./.` is already restricted to git-tracked files, so the
          # target and spotcheck-output directories are excluded automatically.
          src = ./.;

          cargoLock = {
            lockFile = ./Cargo.lock;
            # Git dependencies are not covered by the crates.io hashes in the
            # lockfile, so their source hashes are pinned explicitly here.
            outputHashes = {
              "rodio-0.22.2" = "sha256-ihFMFGWPacxEpH0L4wX9P2GPY6rfZSLzMITFJ65qvvk=";
              "ratatui-image-11.0.6" = "sha256-0n+L0cEY3v2E7tFTSj4NbHL5EKtBfYuq1BkLa+6b+U0=";
            };
          };

          # .cargo/config.toml pins clang + lld as the linker for fast local
          # builds; neither is present in the build sandbox, so drop it and let
          # cargo use the standard toolchain.
          postPatch = ''
            rm -f .cargo/config.toml
          '';

          # A single-package build: the workspace's default member is the
          # blackbird TUI client.
          cargoBuildFlags = [
            "-p"
            "blackbird"
          ];

          nativeBuildInputs = with pkgs; [ pkg-config ];
          buildInputs = deps;

          # The tests are run by CI and in the development shell; the package
          # build only produces the binary.
          doCheck = false;

          meta = {
            description = "A subsonic music client (TUI)";
            homepage = "https://github.com/philpax/blackbird";
            mainProgram = "blackbird";
            platforms = supportedSystems;
          };
        };
    in
    flake-utils.lib.eachSystem supportedSystems (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        deps = systemDeps pkgs;
      in
      {
        packages.default = mkBlackbird pkgs;
        packages.blackbird = mkBlackbird pkgs;

        # Development shell: provides the system dependencies, but deliberately
        # does not build the binary (bring your own Rust toolchain, e.g. via
        # rustup). Binaries built by that toolchain have no RPATH for the
        # system libraries, so the shell also puts them on LD_LIBRARY_PATH.
        # clang and lld are the linker that .cargo/config.toml asks for. The
        # media controls' test starts a session bus of its own with dbus-daemon.
        devShells.default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            pkg-config
            clang
            dbus
            lld
          ];
          buildInputs = deps;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath deps;
        };
      }
    )
    // {
      # Overlay for including blackbird in a wider Nix configuration.
      overlays.default = final: _prev: {
        blackbird = mkBlackbird final;
      };
    };
}
