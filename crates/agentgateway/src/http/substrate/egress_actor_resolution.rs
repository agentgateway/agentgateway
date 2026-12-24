use protos::ateapi::ActorState;
use serde::Deserialize;
use tonic::Code;
use x509_parser::extensions::GeneralName;

use super::{ActorRef, TRACE_POLICY_KIND, valid_resource_name};
use crate::http::Request;
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::transport::stream::{Extension, TCPConnectionInfo, TLSConnectionInfo};
use crate::types::agent::SimpleBackendReferenceWithPolicies;
use crate::*;

#[derive(Clone, Debug)]
pub(crate) struct ActorIdentity {
	pub(crate) atespace: String,
	pub(crate) actor_name: String,
	pub(crate) actor_uid: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WorkerForActorIdentity {
	atespace: String,
	actor_name: String,
	actor_uid: String,
}

/// Validates an actor's identity before accepting a CONNECT tunnel.
#[apply(schema!)]
pub struct EgressActorResolution {
	/// Backend that receives GetActor calls and policies used when connecting to it.
	#[serde(flatten)]
	pub target: SimpleBackendReferenceWithPolicies,
}

impl EgressActorResolution {
	fn identity(req: &Request) -> Result<(ActorRef, String), ProxyError> {
		let certificate = req
			.extensions()
			.get::<TLSConnectionInfo>()
			.and_then(|tls| tls.src_identity.as_ref())
			.and_then(|identity| identity.certificate.as_deref())
			.ok_or_else(|| {
				ProxyError::SubstrateEgressDenied("missing authenticated actor certificate".to_owned())
			})?;
		let pem = pem::parse(certificate.as_bytes()).map_err(|error| {
			ProxyError::SubstrateEgressDenied(format!("invalid actor certificate: {error}"))
		})?;
		let (_, certificate) =
			x509_parser::parse_x509_certificate(pem.contents()).map_err(|error| {
				ProxyError::SubstrateEgressDenied(format!("invalid actor certificate: {error}"))
			})?;
		// TLS already authenticated this certificate. Require the worker identity here:
		// a certificate issued directly to an actor must not authorize a tunnel.
		if certificate.is_ca() {
			return Err(ProxyError::SubstrateEgressDenied(
				"actor certificate is a CA certificate".to_owned(),
			));
		}
		let invalid_identity =
			|| ProxyError::SubstrateEgressDenied("invalid worker-for-actor SPIFFE identity".to_owned());
		let sans = certificate
			.subject_alternative_name()
			.map_err(|_| invalid_identity())?
			.ok_or_else(invalid_identity)?;
		let mut uris = sans
			.value
			.general_names
			.iter()
			.filter_map(|name| match name {
				GeneralName::URI(uri) => Some(*uri),
				_ => None,
			});
		let uri = uris.next().ok_or_else(invalid_identity)?;
		if uris.next().is_some() {
			return Err(ProxyError::SubstrateEgressDenied(
				"actor certificate has multiple URI SANs".to_owned(),
			));
		}
		// Matches Substrate's resources.ActorRefFromWorkerForActorSPIFFEID.
		let (atespace, name) = uri
			.strip_prefix("spiffe://substrate-actor.local/worker-for-actor/")
			.and_then(|path| path.split_once('/'))
			.filter(|(atespace, name)| valid_resource_name(atespace) && valid_resource_name(name))
			.ok_or_else(invalid_identity)?;
		let mut extensions = certificate
			.extensions()
			.iter()
			.filter(|extension| extension.oid.to_id_string() == "1.3.6.1.4.1.11129.2.12.2");
		let extension = extensions.next().ok_or_else(|| {
			ProxyError::SubstrateEgressDenied(
				"actor certificate is missing its worker identity extension".to_owned(),
			)
		})?;
		if extensions.next().is_some() {
			return Err(ProxyError::SubstrateEgressDenied(
				"actor certificate has multiple worker identity extensions".to_owned(),
			));
		}
		let identity: WorkerForActorIdentity =
			serde_json::from_slice(extension.value).map_err(|error| {
				ProxyError::SubstrateEgressDenied(format!(
					"actor certificate has an invalid worker identity extension: {error}"
				))
			})?;
		if identity.atespace != atespace || identity.actor_name != name || identity.actor_uid.is_empty()
		{
			return Err(ProxyError::SubstrateEgressDenied(
				"actor certificate worker identity does not match its SPIFFE identity".to_owned(),
			));
		}
		Ok((
			ActorRef {
				atespace: atespace.to_owned(),
				name: name.to_owned(),
			},
			identity.actor_uid,
		))
	}

	pub(crate) async fn authorize_connect(
		&self,
		inputs: &Arc<ProxyInputs>,
		connection: &Extension,
		req: &mut Request,
	) -> Result<ActorIdentity, ProxyError> {
		self.authorize_request(inputs, connection, req).await
	}

	pub(crate) async fn authorize_request(
		&self,
		inputs: &Arc<ProxyInputs>,
		connection: &Extension,
		req: &mut Request,
	) -> Result<ActorIdentity, ProxyError> {
		connection
			.copy::<TCPConnectionInfo>(req.extensions_mut())
			.expect("tcp connection must be set");
		connection.copy::<TLSConnectionInfo>(req.extensions_mut());
		let (actor, actor_uid) = Self::identity(req)?;
		self
			.authorize(
				&PolicyClient::new(inputs.clone()).with_parent(req),
				&actor,
				&actor_uid,
			)
			.await
	}

	async fn authorize(
		&self,
		client: &PolicyClient,
		actor: &ActorRef,
		actor_uid: &str,
	) -> Result<ActorIdentity, ProxyError> {
		let channel = self
			.target
			.grpc_channel(client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Substrate));
		let mut control = protos::ateapi::control_client::ControlClient::new(channel);
		let result = crate::proxy::dtrace::scope_future(
			Some(TRACE_POLICY_KIND),
			control.get_actor(protos::ateapi::GetActorRequest {
				actor: Some(protos::ateapi::ObjectRef {
					atespace: actor.atespace.clone(),
					name: actor.name.clone(),
				}),
			}),
		)
		.await;
		let current = match result {
			Ok(response) => response.into_inner(),
			Err(status) if matches!(status.code(), Code::Unavailable | Code::DeadlineExceeded) => {
				return Err(ProxyError::SubstrateEgressUnavailable(format!(
					"actor identity check unavailable: {status}"
				)));
			},
			Err(status) => {
				return Err(ProxyError::SubstrateEgressDenied(format!(
					"actor identity check denied: {status}"
				)));
			},
		};
		// RESUMING is persisted with the worker assignment. Booting or restoring
		// workloads may need egress before their wakeup probe makes them RUNNING.
		if !matches!(
			current.status.as_ref().map(|status| status.state()),
			Some(ActorState::Running | ActorState::Resuming)
		) {
			return Err(ProxyError::SubstrateEgressDenied(
				"actor is not running or resuming".to_owned(),
			));
		}
		let current_uid = current
			.metadata
			.map(|metadata| metadata.uid)
			.filter(|uid| !uid.is_empty())
			.ok_or_else(|| {
				ProxyError::SubstrateEgressDenied("actor identity is missing a UID".to_owned())
			})?;
		if current_uid != actor_uid {
			return Err(ProxyError::SubstrateEgressDenied(
				"actor identity changed after certificate issuance".to_owned(),
			));
		}
		Ok(ActorIdentity {
			atespace: actor.atespace.clone(),
			actor_name: actor.name.clone(),
			actor_uid: Some(current_uid),
		})
	}
}

#[cfg(test)]
mod tests {
	use rcgen::{CertificateParams, CustomExtension, KeyPair, SanType};

	use super::*;
	use crate::http::Body;
	use crate::transport::tls::TlsInfo;

	fn request_with_identity(uris: &[&str]) -> Request {
		let mut params = CertificateParams::default();
		params.subject_alt_names = uris
			.iter()
			.map(|uri| SanType::URI((*uri).try_into().unwrap()))
			.collect();
		if let Some((atespace, actor_name)) = uris.first().and_then(|uri| {
			uri
				.strip_prefix("spiffe://substrate-actor.local/worker-for-actor/")
				.and_then(|path| path.split_once('/'))
		}) {
			params
				.custom_extensions
				.push(CustomExtension::from_oid_content(
					&[1, 3, 6, 1, 4, 1, 11129, 2, 12, 2],
					serde_json::to_vec(&serde_json::json!({
						"Atespace": atespace,
						"ActorName": actor_name,
						"ActorUid": "uid-1",
					}))
					.unwrap(),
				));
		}
		request_with_certificate(params)
	}

	fn request_with_certificate(params: CertificateParams) -> Request {
		let certificate = params
			.self_signed(&KeyPair::generate().unwrap())
			.unwrap()
			.pem();
		let mut req = Request::new(Body::empty());
		req.extensions_mut().insert(TLSConnectionInfo {
			src_identity: Some(TlsInfo {
				certificate: Some(certificate.into()),
				..Default::default()
			}),
			..Default::default()
		});
		req
	}

	#[test]
	fn actor_identity_is_parsed_from_the_worker_certificate() {
		for (atespace, name) in [
			("demo", "my-actor"),
			(
				"fd6cab8c-17c8-4c9e-8893-28e28aff724b",
				"045841a7-5dcb-47eb-a76f-6d8460bfe009",
			),
		] {
			let uri = format!("spiffe://substrate-actor.local/worker-for-actor/{atespace}/{name}");
			let (identity, actor_uid) =
				EgressActorResolution::identity(&request_with_identity(&[&uri])).unwrap();
			assert_eq!(identity.atespace, atespace);
			assert_eq!(identity.name, name);
			assert_eq!(actor_uid, "uid-1");
		}
	}

	#[test]
	fn actor_identity_rejects_other_purposes_and_malformed_uris() {
		for uri in [
			"spiffe://substrate-actor.local/actor/demo/my-actor",
			"spiffe://substrate-actor.local/ateom-for-actor/demo/my-actor",
			"spiffe://substrate-actor.local/atespace/demo/actor/my-actor",
			"spiffe://other.local/worker-for-actor/demo/my-actor",
			"https://substrate-actor.local/worker-for-actor/demo/my-actor",
			"spiffe://user@substrate-actor.local/worker-for-actor/demo/my-actor",
			"spiffe://substrate-actor.local:443/worker-for-actor/demo/my-actor",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor?query",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor#fragment",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor/",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor/extra",
			"spiffe://substrate-actor.local/worker-for-actor//my-actor",
			"spiffe://substrate-actor.local/worker-for-actor/demo/",
			"spiffe://substrate-actor.local/worker-for-actor/demo",
			"spiffe://substrate-actor.local/worker-for-actor/de%2Fmo/my-actor",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my%2Factor",
			"spiffe://substrate-actor.local/worker-for-actor/../my-actor",
			"spiffe://substrate-actor.local/worker-for-actor/demo/..",
			"spiffe://substrate-actor.local/worker-for-actor/Demo/my-actor",
			"spiffe://substrate-actor.local/worker-for-actor/demo/My-Actor",
			"spiffe://substrate-actor.local/worker-for-actor/-demo/my-actor",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor-",
		] {
			assert!(
				EgressActorResolution::identity(&request_with_identity(&[uri])).is_err(),
				"{uri}"
			);
		}
	}

	#[test]
	fn actor_identity_requires_exactly_one_uri_san() {
		let uri = "spiffe://substrate-actor.local/worker-for-actor/demo/my-actor";
		for uris in [vec![], vec![uri, uri], vec![uri, "https://example.com"]] {
			assert!(EgressActorResolution::identity(&request_with_identity(&uris)).is_err());
		}
		let params = CertificateParams::new(vec!["example.com".to_owned()]).unwrap();
		assert!(EgressActorResolution::identity(&request_with_certificate(params)).is_err());
		let mut params = CertificateParams::default();
		params
			.subject_alt_names
			.push(SanType::URI(uri.try_into().unwrap()));
		assert!(EgressActorResolution::identity(&request_with_certificate(params)).is_err());
	}

	#[test]
	fn actor_identity_rejects_ca_certificates() {
		let mut params = CertificateParams::default();
		params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
		params.subject_alt_names.push(SanType::URI(
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor"
				.try_into()
				.unwrap(),
		));
		assert!(EgressActorResolution::identity(&request_with_certificate(params)).is_err());
	}

	#[test]
	fn legacy_extension_cannot_authorize_a_tunnel() {
		let mut params = CertificateParams::default();
		params
			.custom_extensions
			.push(CustomExtension::from_oid_content(
				&[1, 3, 6, 1, 4, 1, 11129, 2, 12, 2],
				br#"{"Atespace":"demo","ActorName":"my-actor","ActorUid":"uid-1","Purpose":"atunnel"}"#
					.to_vec(),
			));
		assert!(EgressActorResolution::identity(&request_with_certificate(params)).is_err());
	}

	#[test]
	fn actor_identity_requires_an_authenticated_certificate() {
		let mut req = Request::new(Body::empty());
		req.headers_mut().insert(
			"x-forwarded-client-cert",
			"spiffe://substrate-actor.local/worker-for-actor/demo/my-actor"
				.parse()
				.unwrap(),
		);
		assert!(EgressActorResolution::identity(&req).is_err());
		req.extensions_mut().insert(TLSConnectionInfo::default());
		assert!(EgressActorResolution::identity(&req).is_err());
	}
}
