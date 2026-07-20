use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

const SOCKET_PATH_SUFFIX: &str = "nix-eq.sock";

#[derive(Parser)]
#[command(name = "nix-eq", about = "Declarative PipeWire Equalizer Daemon")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Serialize, Deserialize, Debug)]
enum Commands {
    Daemon,
    CurrentPreset,
    Toggle { preset_name: String },
    Off,
    On,
    ListPresets,
    ShowConfig { preset_name: String },
}

#[derive(Deserialize, Clone)]
struct DaemonConfig {
    presets: HashMap<String, PathBuf>,
}

struct DaemonState {
    config: DaemonConfig,
    active_preset: Option<String>,
    is_on: bool,
    pw_child: Option<std::process::Child>,
}
fn get_socket_path() -> PathBuf {
    let xdg_runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(xdg_runtime).join(SOCKET_PATH_SUFFIX)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Daemon => run_daemon(),
        cmd => send_command(cmd),
    }
}

fn send_command(cmd: Commands) -> Result<()> {
    let socket_path = get_socket_path();
    let mut stream = UnixStream::connect(&socket_path)
        .context("Daemon is not running. Start it with 'nix-eq daemon'")?;
    
    let msg = format!("{}\n", serde_json::to_string(&cmd)?);
    stream.write_all(msg.as_bytes())?;
    
    let mut reader = BufReader::new(&stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;
    
    println!("{}", response.trim());
    Ok(())
}

fn run_daemon() -> Result<()> {
    let config_path = PathBuf::from("/etc/nix-eq.json");
    let config_data = fs::read_to_string(&config_path).unwrap_or_else(|_| {
        println!("Warning: Could not read {:?}. Proceeding with empty config.", config_path);
        r#"{"presets": {}}"#.to_string()
    });
    let config: DaemonConfig = serde_json::from_str(&config_data)?;

    let state = Arc::new(Mutex::new(DaemonState {
        config,
        active_preset: None,
        is_on: true,
        pw_child: None,
    }));

    let socket_path = get_socket_path();
    if socket_path.exists() {
        fs::remove_file(&socket_path)?;
    }

    let listener = UnixListener::bind(&socket_path)?;
    println!("Daemon listening on {:?}", socket_path);

    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => {
                let state_clone = Arc::clone(&state);
                thread::spawn(move || {
                    let stream_clone = stream.try_clone().expect("Failed to clone stream");
                    let mut reader = BufReader::new(stream_clone);
                    let mut buffer = String::new();
                    
                    if reader.read_line(&mut buffer).is_ok() && !buffer.trim().is_empty() {
                        if let Ok(cmd) = serde_json::from_str::<Commands>(&buffer) {
                            let response = handle_command(cmd, state_clone);
                            let _ = stream.write_all(format!("{}\n", response).as_bytes());
                        }
                    }
                });
            }
            Err(err) => eprintln!("Connection failed: {}", err),
        }
    }
    Ok(())
}

fn handle_command(cmd: Commands, state: Arc<Mutex<DaemonState>>) -> String {
    let mut st = state.lock().unwrap();
    match cmd {
        Commands::CurrentPreset => {
            if !st.is_on { "Equalizer is OFF".to_string() } else { st.active_preset.clone().unwrap_or_else(|| "None".to_string()) }
        }
        Commands::Toggle { preset_name } => {
            if Some(&preset_name) == st.active_preset.as_ref() && st.is_on {
                st.is_on = false;
                apply_eq(&mut st);
                "Equalizer turned OFF".to_string()
            } else {
                if !st.config.presets.contains_key(&preset_name) {
                    return format!("Preset '{}' not found", preset_name);
                }
                st.active_preset = Some(preset_name.clone());
                st.is_on = true;
                apply_eq(&mut st);
                format!("Toggled preset to: {}", preset_name)
            }
        }
        Commands::Off => { st.is_on = false; apply_eq(&mut st); "Equalizer turned OFF".to_string() }
        Commands::On => {
            if st.active_preset.is_none() { return "No preset selected to turn on".to_string(); }
            st.is_on = true; apply_eq(&mut st); "Equalizer turned ON".to_string()
        }
        Commands::ListPresets => {
            let presets: Vec<String> = st.config.presets.keys().cloned().collect();
            if presets.is_empty() { "No presets configured".to_string() } else { presets.join("\n") }
        }
        Commands::ShowConfig { preset_name } => {
            if let Some(path) = st.config.presets.get(&preset_name) {
                fs::read_to_string(path).unwrap_or_else(|_| "Failed to read file".to_string())
            } else { "Preset not found".to_string() }
        }
        _ => "Invalid command".to_string(),
    }
}

fn apply_eq(state: &mut DaemonState) {
    if let Some(mut child) = state.pw_child.take() {
        let _ = child.kill();
        let _ = child.wait();
        println!("Destroyed previous EQ process.");
    }
    
    if !state.is_on { return; }
    
    let preset_name = match &state.active_preset {
        Some(p) => p,
        None => return,
    };
    
    let path = &state.config.presets[preset_name];
    let eq_data = fs::read_to_string(path).unwrap_or_default();
    let eq_config = parse_autoeq(&eq_data);
    
    let args_json = generate_pw_args(&eq_config);
    
    let conf_json = json!({
        "context.modules": [
            {
                "name": "libpipewire-module-rt",
                "flags": [ "ifexists", "nofail" ]
            },
            { "name": "libpipewire-module-protocol-native" },
            { "name": "libpipewire-module-client-node" },
            { "name": "libpipewire-module-adapter" },
            {
                "name": "libpipewire-module-filter-chain",
                "args": args_json
            }
        ]
    });
    
    let conf_path = get_socket_path().with_extension("conf");
    if let Err(e) = fs::write(&conf_path, serde_json::to_string_pretty(&conf_json).unwrap()) {
        println!("Failed to write conf file: {}", e);
        return;
    }
    
    let child = Command::new("pipewire")
        .arg("-c")
        .arg(&conf_path)
        .spawn();
        
    match child {
        Ok(child_proc) => {
            println!("Successfully spawned EQ process (PID: {}).", child_proc.id());
            state.pw_child = Some(child_proc);
        }
        Err(e) => println!("Error spawning pipewire process: {}", e),
    }
}

struct EqNode { typ: String, freq: f32, gain: f32, q: f32 }
struct EqConfig { preamp: f32, nodes: Vec<EqNode> }

fn parse_autoeq(data: &str) -> EqConfig {
    let preamp_re = Regex::new(r"Preamp:\s+([-0-9.]+)\s+dB").unwrap();
    let filter_re = Regex::new(r"Filter\s+\d+:\s+ON\s+(PK|LSC|HSC)\s+Fc\s+([0-9.]+)\s+Hz\s+Gain\s+([-0-9.]+)\s+dB\s+Q\s+([0-9.]+)").unwrap();
    
    let mut preamp = 0.0;
    if let Some(cap) = preamp_re.captures(data) {
        preamp = cap[1].parse().unwrap_or(0.0);
    }

    let mut nodes = Vec::new();
    for cap in filter_re.captures_iter(data) {
        let typ = match &cap[1] {
            "LSC" => "bq_lowshelf",
            "HSC" => "bq_highshelf",
            "PK" => "bq_peaking",
            _ => continue,
        };
        nodes.push(EqNode {
            typ: typ.to_string(),
            freq: cap[2].parse().unwrap_or(1000.0),
            gain: cap[3].parse().unwrap_or(0.0),
            q: cap[4].parse().unwrap_or(1.0),
        });
    }
    EqConfig { preamp, nodes }
}

fn generate_pw_args(config: &EqConfig) -> serde_json::Value {
    let mut pw_nodes = Vec::new();
    let mut pw_links = Vec::new();

    pw_nodes.push(json!({
        "type": "builtin", "label": "bq_highshelf", "name": "preamp_L",
        "control": { "Freq": 0.0, "Gain": config.preamp, "Q": 1.0 }
    }));
    pw_nodes.push(json!({
        "type": "builtin", "label": "bq_highshelf", "name": "preamp_R",
        "control": { "Freq": 0.0, "Gain": config.preamp, "Q": 1.0 }
    }));

    for (i, n) in config.nodes.iter().enumerate() {
        pw_nodes.push(json!({
            "type": "builtin", "label": n.typ, "name": format!("eq_node_L_{}", i),
            "control": { "Freq": n.freq, "Gain": n.gain, "Q": n.q }
        }));
        pw_nodes.push(json!({
            "type": "builtin", "label": n.typ, "name": format!("eq_node_R_{}", i),
            "control": { "Freq": n.freq, "Gain": n.gain, "Q": n.q }
        }));
    }

    if !config.nodes.is_empty() {
        pw_links.push(json!({ "output": "preamp_L:Out", "input": "eq_node_L_0:In" }));
        pw_links.push(json!({ "output": "preamp_R:Out", "input": "eq_node_R_0:In" }));
        
        for i in 0..(config.nodes.len() - 1) {
            pw_links.push(json!({ "output": format!("eq_node_L_{}:Out", i), "input": format!("eq_node_L_{}:In", i + 1) }));
            pw_links.push(json!({ "output": format!("eq_node_R_{}:Out", i), "input": format!("eq_node_R_{}:In", i + 1) }));
        }
    }

    let inputs = vec!["preamp_L:In", "preamp_R:In"];
    
    let outputs = if config.nodes.is_empty() {
        vec!["preamp_L:Out".to_string(), "preamp_R:Out".to_string()]
    } else {
        vec![
            format!("eq_node_L_{}:Out", config.nodes.len() - 1),
            format!("eq_node_R_{}:Out", config.nodes.len() - 1)
        ]
    };

    json!({
        "node.description": "Nix-EQ",
        "media.name": "Nix-EQ",
        "filter.graph": {
            "nodes": pw_nodes,
            "links": pw_links,
            "inputs": inputs,
            "outputs": outputs
        },
        "capture.props": {
            "node.name": "effect_input.nix_eq",
            "media.class": "Audio/Sink",
            "audio.channels": 2,
            "audio.position": [ "FL", "FR" ],
            "priority.session": 1500,
            "priority.driver": 1500
        },
        "playback.props": {
            "node.name": "effect_output.nix_eq",
            "node.passive": true,
            "audio.channels": 2,
            "audio.position": [ "FL", "FR" ]
        }
    })
}
