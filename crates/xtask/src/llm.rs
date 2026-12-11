use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

use agent_llm::conversion::ir::{self, Drops, ReadIntoIr, WriteFromIr};
use agent_llm::types;
use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use serde::Serialize;

#[derive(Parser)]
#[command(name = "llm", about = "Translate LLM payloads through the IR")]
struct Args {
	/// Source wire format
	#[arg(long)]
	from: FromFormat,
	/// Destination format
	#[arg(long)]
	to: ToFormat,
	/// Translate a response instead of a request
	#[arg(long)]
	response: bool,
	/// Print dropped fields to stderr as JSON
	#[arg(long)]
	drops: bool,
	/// Input JSON file (defaults to stdin)
	input: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum FromFormat {
	Completions,
	Messages,
	Responses,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ToFormat {
	Completions,
	Messages,
	Responses,
	Ir,
}

pub fn translate_command() -> Result<()> {
	let args = Args::parse_from(env::args().skip(1));
	let input = match &args.input {
		Some(path) => fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?,
		None => {
			let mut buf = String::new();
			io::stdin().read_to_string(&mut buf).context("read stdin")?;
			buf
		},
	};

	let mut drops = Drops::new(args.drops);
	let output = if args.response {
		translate_response(&input, args.from, args.to, &mut drops)?
	} else {
		translate_request(&input, args.from, args.to, &mut drops)?
	};

	println!("{output}");
	if args.drops && !drops.items().is_empty() {
		eprintln!("{}", serde_json::to_string_pretty(drops.items())?);
	}
	Ok(())
}

fn translate_request(
	input: &str,
	from: FromFormat,
	to: ToFormat,
	drops: &mut Drops,
) -> Result<String> {
	let req: ir::Request = match from {
		FromFormat::Completions => {
			let wire: types::completions::typed::Request =
				serde_json::from_str(input).context("parse completions request")?;
			wire.into_ir(drops)?
		},
		FromFormat::Messages => {
			let wire: types::messages::typed::Request =
				serde_json::from_str(input).context("parse messages request")?;
			wire.into_ir(drops)?
		},
		FromFormat::Responses => bail!("responses request -> IR is not supported yet"),
	};

	match to {
		ToFormat::Ir => pretty(&req),
		ToFormat::Completions => {
			let wire = types::completions::typed::Request::from_ir(req, drops)?;
			pretty(&wire)
		},
		ToFormat::Messages => {
			let wire = types::messages::typed::Request::from_ir(req, (None, drops))?;
			pretty(&wire)
		},
		ToFormat::Responses => {
			let wire = types::responses::Request::from_ir(req, drops)?;
			pretty(&wire)
		},
	}
}

fn translate_response(
	input: &str,
	from: FromFormat,
	to: ToFormat,
	drops: &mut Drops,
) -> Result<String> {
	let reply: ir::Reply = match from {
		FromFormat::Completions => {
			let wire: types::completions::typed::Response =
				serde_json::from_str(input).context("parse completions response")?;
			wire.into_ir(drops)?
		},
		FromFormat::Messages => {
			let wire: types::messages::typed::MessagesResponse =
				serde_json::from_str(input).context("parse messages response")?;
			wire.into_ir(drops)?
		},
		FromFormat::Responses => {
			let wire: types::responses::typed::Response =
				serde_json::from_str(input).context("parse responses response")?;
			wire.into_ir(drops)?
		},
	};

	match to {
		ToFormat::Ir => pretty(&reply),
		ToFormat::Completions => {
			let wire = types::completions::typed::Response::from_ir(reply, drops)?;
			pretty(&wire)
		},
		ToFormat::Messages => {
			let wire = types::messages::typed::MessagesResponse::from_ir(reply, ())?;
			pretty(&wire)
		},
		ToFormat::Responses => bail!("IR -> responses response is not supported yet"),
	}
}

fn pretty(value: &impl Serialize) -> Result<String> {
	Ok(serde_json::to_string_pretty(value)?)
}
