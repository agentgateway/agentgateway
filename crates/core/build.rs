use std::env;
use std::process::Command;

fn main() {
	let out_dir = env::var("OUT_DIR").unwrap();
	// The profile directory is the one before `build`: `<profile>/build/<pkg>-<hash>/out`, or
	// `<profile>/build/<pkg>/<hash>/out` with the newer cargo build-dir layout.
	let parts: Vec<&str> = out_dir.split(std::path::MAIN_SEPARATOR).collect();
	let profile_name = parts
		.iter()
		.rposition(|p| *p == "build")
		.and_then(|i| i.checked_sub(1))
		.map(|i| parts[i])
		.unwrap_or("unknown");
	let target = env::var("TARGET").unwrap();

	let output = if cfg!(target_os = "windows") {
		Command::new("powershell.exe")
			.arg("../../tools/report_build_info.ps1")
			.output()
	} else {
		Command::new("../../tools/report_build_info.sh").output()
	};

	match output {
		Ok(output) => {
			for line in String::from_utf8(output.stdout).unwrap().lines() {
				// Each line looks like `agentgateway.dev.buildGitRevision=abc`
				if let Some((key, value)) = line.split_once('=') {
					#[allow(clippy::double_ended_iterator_last)]
					let key = key.split('.').last().unwrap();
					println!("cargo:rustc-env=AGENTGATEWAY_BUILD_{key}={value}");
				} else {
					println!("cargo:warning=invalid build output {line}");
				}
			}
		},
		Err(err) => {
			println!("cargo:warning={err}");
		},
	};
	println!(
		"cargo:rustc-env=AGENTGATEWAY_BUILD_RUSTC_VERSION={}",
		rustc_version::version().unwrap()
	);
	println!("cargo:rustc-env=AGENTGATEWAY_BUILD_PROFILE_NAME={profile_name}");
	println!("cargo:rustc-env=AGENTGATEWAY_BUILD_TARGET={target}");
	println!("cargo:rerun-if-env-changed=VERSION");
}
