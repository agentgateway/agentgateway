// Golden tests for policy precedence: xDS -> store -> effective policies
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use agent_xds::{Handler, XdsResource, XdsUpdate};

use super::{BindStore, BindStoreUpdater};
use crate::types::proto::agent::Resource;
use crate::types::proto::agent::resource::Kind;

fn resource_name(r: &Resource) -> String {
	match r.kind.as_ref().expect("resource kind") {
		Kind::Bind(x) => format!("bind/{}", x.key),
		Kind::Listener(x) => format!("listener/{}", x.key),
		Kind::Backend(x) => format!("backend/{}", x.key),
		Kind::Route(x) => format!("route/{}", x.key),
		Kind::RouteGroup(x) => format!("route_group/{}", x.key),
		Kind::ModelRoute(x) => format!("model_route/{}", x.key),
		Kind::TcpRoute(x) => format!("tcp_route/{}", x.key),
		Kind::UdpRoute(x) => format!("udp_route/{}", x.key),
		Kind::Policy(x) => format!("policy/{}", x.key),
		other => panic!("unsupported resource in golden: {other:?}"),
	}
}

#[derive(serde::Serialize)]
struct Output {
	#[serde(skip_serializing_if = "Vec::is_empty")]
	rejected: Vec<String>,
	listeners: BTreeMap<String, serde_json::Value>,
}

fn run(name: &str) {
	let path = Path::new("src/store/testdata/effective_policies").join(format!("{name}.yaml"));
	let input = std::fs::read_to_string(&path).unwrap();
	let resources: Vec<serde_json::Value> = crate::serdes::yaml::from_str(&input).unwrap();
	let mut updates = resources
		.into_iter()
		.map(|v| {
			let resource = protos::xds_json::resource_from_json(v).unwrap();
			XdsUpdate::Update(XdsResource {
				name: resource_name(&resource).into(),
				resource,
			})
		})
		.collect::<Vec<_>>()
		.into_iter();

	let updater = BindStoreUpdater::new(Arc::new(RwLock::new(BindStore::with_ipv6_enabled(true))));
	let rejected = match updater.handle(Box::new(&mut updates)) {
		Ok(()) => vec![],
		Err(rejects) => rejects.iter().map(ToString::to_string).collect(),
	};
	let listeners = updater
		.dump()
		.binds
		.into_iter()
		.flat_map(|b| b.listeners)
		.map(|(key, l)| {
			(
				key.to_string(),
				serde_json::to_value(l.effective_policies).unwrap(),
			)
		})
		.collect();

	insta::with_settings!({
		description => format!("xDS -> effective policies per listener for {name}"),
		omit_expression => true,
		prepend_module_to_snapshot => false,
		snapshot_path => "testdata/effective_policies",
		sort_maps => true,
	}, {
		insta::assert_yaml_snapshot!(name, Output { rejected, listeners });
	});
}

#[test]
fn policy_overlap() {
	run("policy_overlap");
}

#[test]
fn api_key_layers() {
	run("api_key_layers");
}
