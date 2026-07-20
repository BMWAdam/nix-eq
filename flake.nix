{
  description = "Declarative PipeWire Equalizer Daemon in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
      in
      {
        packages.default = pkgs.rustPlatform.buildRustPackage {
          pname = "nix-eq";
          version = "0.1.0";
          src = ./.;
          cargoLock = {
            lockFile = ./Cargo.lock;
          };
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.pipewire ];
        };
      }
    ) // {
      nixosModules.default = { config, lib, pkgs, ... }:
        with lib;
        let
          cfg = config.services.nix-eq;
        in
        {
          options.services.nix-eq = {
            enable = mkEnableOption "Enable nix-eq daemon";
            presets = mkOption {
              type = types.attrsOf types.path;
              default = { };
              description = "Key-value mapping of preset names to AutoEQ txt file paths.";
            };
          };

          config = mkIf cfg.enable {
            environment.systemPackages = [ self.packages.${pkgs.system}.default ];

            environment.etc."nix-eq.json".text = builtins.toJSON {
              presets = cfg.presets;
            };

            systemd.user.services.nix-eqd = {
              description = "Nix-EQ PipeWire Daemon";
              wantedBy = [ "pipewire.service" ];
              after = [ "pipewire.service" ];
              path = [ pkgs.pipewire ]; # Ensures pw-cli is in path for the daemon
              serviceConfig = {
                ExecStart = "${self.packages.${pkgs.system}.default}/bin/nix-eq daemon";
                Restart = "on-failure";
              };
            };
          };
        };
    };
}
