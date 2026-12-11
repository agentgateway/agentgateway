#[cfg(feature = "full")]
mod cel;
#[cfg(feature = "llm")]
mod llm;
#[cfg(feature = "full")]
mod metrics;
#[cfg(feature = "full")]
mod schema;
#[cfg(feature = "full")]
mod tracing;

use std::env::args;

use anyhow::{Context, Result, bail};

enum Task {
	#[cfg(feature = "full")]
	Schema,
	#[cfg(feature = "full")]
	Metrics,
	#[cfg(feature = "full")]
	Tracing,
	#[cfg(feature = "full")]
	Cel,
	#[cfg(feature = "llm")]
	Llm,
}

fn get_task() -> Result<Task> {
	let message =
		"argument is missing. Example usage: \ncargo xtask <schema|metrics|tracing|cel|llm>";
	let arg = args().nth(1).context(message)?;
	match arg.as_str() {
		#[cfg(feature = "full")]
		"schema" => Ok(Task::Schema),
		#[cfg(feature = "full")]
		"metrics" => Ok(Task::Metrics),
		#[cfg(feature = "full")]
		"tracing" => Ok(Task::Tracing),
		#[cfg(feature = "full")]
		"cel" => Ok(Task::Cel),
		#[cfg(feature = "llm")]
		"llm" => Ok(Task::Llm),
		arg => bail!("unknown task: {}", arg),
	}
}

fn main() -> Result<()> {
	match get_task()? {
		#[cfg(feature = "full")]
		Task::Schema => schema::generate_schema(),
		#[cfg(feature = "full")]
		Task::Metrics => metrics::generate_metrics(),
		#[cfg(feature = "full")]
		Task::Tracing => tracing::generate_tracing(),
		#[cfg(feature = "full")]
		Task::Cel => cel::evaluate_command(),
		#[cfg(feature = "llm")]
		Task::Llm => llm::translate_command(),
	}
}
