use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{PathBuf};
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
    pw_module_id: Option<String>,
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
        pw_module_id: None,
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
                        match serde_json::from_str::<Commands>(&buffer) {
                            Ok(cmd) => {
                                let response = handle_command(cmd, state_clone);
                                let _ = stream.write_all(format!("{}\n", response).as_bytes());
                            }
                            Err(e) => {
                                let _ = stream.write_all(format!("Error parsing command: {}\n", e).as_bytes());
                            }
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
            if !st.is_on {
                "Equalizer is OFF".to_string()
            } else {
                st.active_preset.clone().unwrap_or_else(|| "None".to_string())
            }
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
        Commands::Off => {
            st.is_on = false;
            apply_eq(&mut st);
            "Equalizer turned OFF".to_string()
        }
        Commands::On => {
            if st.active_preset.is_none() {
                return "No preset selected to turn on".to_string();
            }
            st.is_on = true;
            apply_eq(&mut st);
            "Equalizer turned ON".to_string()
        }
        Commands::ListPresets => {
            let presets: Vec<String> = st.config.presets.keys().cloned().collect();
            if presets.is_empty() { "No presets configured".to_string() } else { presets.join("\n") }
        }
        Commands::ShowConfig { preset_name } => {
            if let Some(path) = st.config.presets.get(&preset_name) {
                fs::read_to_string(path).unwrap_or_else(|_| "Failed to read file".to_string())
            } else {
                "Preset not found".to_string()
            }
        }
        _ => "Invalid command".to_string(),
    }
}

fn apply_eq(state: &mut DaemonState) {
    if let Some(id) = &state.pw_module_id {
        let _ = Command::new("pw-cli").arg("destroy").arg(id).output();
        state.pw_module_id = None;
    }
    if !state.is_on { return; }
    let preset_name = match &state.active_preset {
        Some(p) => p,
        None => return,
    };
    let path = &state.config.presets[preset_name];
    let eq_data = fs::read_to_string(path).unwrap_or_default();
    let nodes = parse_autoeq(&eq_data);
    if nodes.is_empty() { return; }
    let conf_path = get_socket_path().with_extension("conf");
    let conf_content = generate_pw_conf(&nodes);
    fs::write(&conf_path, conf_content).unwrap();

    let output = Command::new("pw-cli")
        .args(&["load-module", "libpipewire-module-filter-chain", &format!("config.name={}", conf_path.display())])
        .output();
    if let Ok(out) = output {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if let Some(id) = stdout.split_whitespace().last() {
            state.pw_module_id = Some(id.to_string());
        }
    }
}

struct EqNode { typ: String, freq: f32, gain: f32, q: f32 }

fn parse_autoeq(data: &str) -> Vec<EqNode> {
    let re = Regex::new(r"Filter\s+\d+:\s+ON\s+(PK|LSC|HSC)\s+Fc\s+([0-9.]+)\s+Hz\s+Gain\s+([-0-9.]+)\s+dB\s+Q\s+([0-9.]+)").unwrap();
    let mut nodes = Vec::new();
    for cap in re.captures_iter(data) {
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
    nodes
}

fn generate_pw_conf(nodes: &[EqNode]) -> String {
    let mut conf = String::from("filter.graph = {\n  nodes = [\n");
    for (i, node) in nodes.iter().enumerate() {
        conf.push_str(&format!(
            "    {{ type = builtin label = biquad name = eq_node_{} control = {{ type = {} Freq = {} Gain = {} Q = {} }} }}\n",
            i, node.typ, node.freq, node.gain, node.q
        ));
    }
    conf.push_str("  ]\n  inputs = [ \"eq_node_0:In\" ]\n");
    conf.push_str(&format!("  outputs = [ \"eq_node_{}:Out\" ]\n", nodes.len() - 1));
    conf.push_str("}\n");
    conf
}