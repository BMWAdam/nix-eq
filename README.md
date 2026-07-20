# nix-eq
A declarative PipeWire equalizer daemon written in Rust, designed for NixOS.

## Motivation?
I didn't find anything that would suit my needs when creating my nixos configuration.

It reads standard AutoEQ text files, parses the EQ nodes, and translates them dynamically into PipeWire filter-chain configurations. You can hot-swap presets via a simple CLI.

# usage
The tool runs a background daemon (`nix-eq daemon`) and provides a CLI client that communicates with it.

```bash
nix-eq list-presets
nix-eq toggle <preset_name>
nix-eq current-preset
nix-eq off
nix-eq on
```

# nixos setup
The flake exposes a NixOS module to map your EQ text files directly to preset names.


*Example configuration:*
```nix
# flake.nix
inputs.nix-eq.url = "github:BMWAdam/nix-eq";

# configuration.nix
services.nix-eq = {
  enable = true;
  presets = {
    sony = ./apo/sony.txt; 
  };
};

# if you want to automatically apply a preset when the daemon starts:
systemd.user.services.nix-eqd.postStart = ''
  sleep 2
  /run/current-system/sw/bin/nix-eq toggle sony
'';
```

# autoeq format
The daemon expects standard AutoEQ Parametric EQ files. For example, your ./apo/sony.txt should look something like this:
```txt
Preamp: -4.87 dB
Filter 1: ON LSC Fc 105.0 Hz Gain -4.2 dB Q 0.70
Filter 2: ON PK Fc 46.0 Hz Gain 0.6 dB Q 1.96
Filter 3: ON PK Fc 129.6 Hz Gain -0.5 dB Q 1.76
Filter 4: ON PK Fc 196.1 Hz Gain -2.4 dB Q 0.81
Filter 5: ON PK Fc 1279.8 Hz Gain 3.1 dB Q 1.16
Filter 6: ON PK Fc 1982.3 Hz Gain -1.8 dB Q 3.80
Filter 7: ON PK Fc 3025.6 Hz Gain -2.7 dB Q 1.54
Filter 8: ON PK Fc 3549.3 Hz Gain 2.5 dB Q 5.98
Filter 9: ON PK Fc 7558.0 Hz Gain 5.7 dB Q 2.10
Filter 10: ON HSC Fc 10000.0 Hz Gain -3.8 dB Q 0.70
```
(taken from [AutoEq Website](https://autoeq.app)) Credit to Kuulokenurkka for this preset.

see [My system config](https://github.com/BMWAdam/nixos-config/blob/main/modules/omnibook/audio.nix) for more details.
