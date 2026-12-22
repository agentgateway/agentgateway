pub(crate) mod ateattr;
mod doh;
mod egress;
mod egress_actor_resolution;
mod ingress;

pub(crate) use doh::serve_doh;
pub use egress::SubstrateEgress;
pub(crate) use egress::{EgressRequestProtocol, EgressTlsMode, authorize_tls, reject_upgrade};
pub(crate) use egress_actor_resolution::ActorIdentity;
pub use egress_actor_resolution::EgressActorResolution;
pub use ingress::SubstrateIngress;
pub(crate) use ingress::{
	STALE_ASSIGNMENT_HEADER, SubstrateRequestState, is_stale_assignment, stale_assignment_unavailable,
};

const CACHE_CAPACITY: usize = 10_000;
const TRACE_POLICY_KIND: &str = "substrate";
const FETCH_SECRET_RPC: &str = "/substrate.credprovider.v1.CredentialProvider/FetchSecret";
const GET_ACTOR_EGRESS_POLICY_RPC: &str = "/substrate.ateapi.v1.Control/GetActorEgressPolicy";
const MINT_ACTOR_CERTIFICATE_RPC: &str = "/substrate.ateapi.v1.Control/MintActorCertificate";
const MINT_ACTOR_JWT_RPC: &str = "/substrate.ateapi.v1.Control/MintActorJwt";
const RESUME_ACTOR_RPC: &str = "/substrate.ateapi.v1.Control/ResumeActor";

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct ActorRef {
	atespace: String,
	name: String,
}

fn valid_resource_name(name: &str) -> bool {
	let bytes = name.as_bytes();
	(1..=63).contains(&bytes.len())
		&& bytes.first().is_some_and(u8::is_ascii_alphanumeric)
		&& bytes.last().is_some_and(u8::is_ascii_alphanumeric)
		&& bytes
			.iter()
			.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}
