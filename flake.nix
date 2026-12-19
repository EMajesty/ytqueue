{
  description = "Terminal queue manager for running yt-dlp in parallel with ratatui";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs =
    { self, nixpkgs }:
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
          f {
            inherit system;
            pkgs = nixpkgs.legacyPackages.${system};
          }
        );
      mkPackage =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
          pname = "ytqueue";
          version = "0.1.0";
          src = pkgs.lib.cleanSource ./.;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          nativeBuildInputs = [ pkgs.makeWrapper ];

          postFixup = ''
            wrapProgram $out/bin/ytqueue \
              --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.yt-dlp pkgs.ffmpeg ]}
          '';

          meta = {
            description = "Terminal UI to queue and run yt-dlp downloads in parallel";
            mainProgram = "ytqueue";
            platforms = pkgs.lib.platforms.unix;
          };
        };
    in
    {
      packages = forAllSystems (
        { pkgs, ... }:
        let
          ytqueue = mkPackage pkgs;
        in
        {
          inherit ytqueue;
          default = ytqueue;
        }
      );

      apps = forAllSystems (
        { system, ... }:
        {
          default = {
            type = "app";
            program = "${self.packages.${system}.ytqueue}/bin/ytqueue";
          };
          ytqueue = {
            type = "app";
            program = "${self.packages.${system}.ytqueue}/bin/ytqueue";
          };
        }
      );

      devShells = forAllSystems (
        { pkgs, ... }:
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              rust-analyzer
              yt-dlp
              ffmpeg
            ];
          };
        }
      );

      overlays.default = final: _prev: {
        ytqueue = mkPackage final;
      };
    };
}
