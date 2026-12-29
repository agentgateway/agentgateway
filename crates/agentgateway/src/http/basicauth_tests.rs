use super::*;
use crate::http::auth::AuthorizationLocation;

fn create_test_htpasswd() -> String {
	r#"testuser:$2y$05$rhjrEU0aFts7v/4WVz20uOlkI3eekXwvBRV6Q3TcYX46DhOhC42au
admin:$apr1$Q/5qL8KZ$IZqKxM0kZQPsQqH9Lp9bL.
	"#
	.to_string()
}

#[tokio::test]
async fn test_valid_credentials() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		super::default_authorization_location(),
	);

	// Create a mock request with valid credentials
	let mut req = ::http::Request::builder()
		.uri("http://example.com")
		.header(
			"Authorization",
			"Basic dGVzdHVzZXI6dGVzdDEyMw==", // testuser:test123 base64 encoded
		)
		.body(crate::http::Body::empty())
		.unwrap();

	let result = auth.verify(&mut req).await;
	assert!(result.is_ok());
}

#[tokio::test]
async fn test_invalid_credentials_strict_mode() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		super::default_authorization_location(),
	);

	// Create a mock request with invalid credentials
	let mut req = ::http::Request::builder()
		.uri("http://example.com")
		.header(
			"Authorization",
			"Basic dGVzdHVzZXI6d3JvbmdwYXNz", // testuser:wrongpass base64 encoded
		)
		.body(crate::http::Body::empty())
		.unwrap();

	let result = auth.verify(&mut req).await;
	assert!(result.is_err());
}

#[tokio::test]
async fn test_missing_credentials_strict_mode() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		super::default_authorization_location(),
	);

	// Create a mock request without credentials
	let mut req = ::http::Request::builder()
		.uri("http://example.com")
		.body(crate::http::Body::empty())
		.unwrap();

	let result = auth.verify(&mut req).await;
	assert!(result.is_err());
}

#[tokio::test]
async fn test_missing_credentials_optional_mode() {
	use crate::http::require_authentication::{AuthCredential, RequireAuthentication};

	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		Some("staff".into()),
		Mode::Optional,
		super::default_authorization_location(),
	);

	// Create a mock request without credentials
	let mut req = ::http::Request::builder()
		.uri("http://example.com")
		.body(crate::http::Body::empty())
		.unwrap();

	let result = auth.verify(&mut req).await;
	assert!(result.unwrap().is_none());

	let mut policy = RequireAuthentication {
		accepts: vec![],
		login_page: None,
	};
	let _ = crate::test_helpers::test_policy(&policy, &mut req)
		.await
		.unwrap();
	policy.accepts.push(AuthCredential::BasicAuth);
	let err = crate::test_helpers::test_policy(&policy, &mut req)
		.await
		.err()
		.unwrap();
	let response = err.into_response_with_grpc(false);
	assert_eq!(response.status(), 401);
	assert_eq!(
		response.headers()[::http::header::WWW_AUTHENTICATE],
		r#"Basic realm="staff""#
	);
}

#[tokio::test]
async fn test_query_parameter_credentials() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		AuthorizationLocation::QueryParameter {
			name: "auth".into(),
		},
	);

	let mut req = ::http::Request::builder()
		.uri("http://example.com?auth=dGVzdHVzZXI6dGVzdDEyMw==&keep=yes")
		.body(crate::http::Body::empty())
		.unwrap();

	let _ = crate::test_helpers::test_policy(&auth, &mut req)
		.await
		.expect("basic auth should validate");
	assert_eq!(req.uri().to_string(), "http://example.com/?keep=yes");
	assert!(req.extensions().get::<Claims>().is_some());
}

fn proxy_authorization_location() -> AuthorizationLocation {
	AuthorizationLocation::Header {
		name: ::http::header::PROXY_AUTHORIZATION,
		prefix: Some("Basic ".into()),
	}
}

/// A forward proxy reading `Proxy-Authorization` must challenge with 407 + `Proxy-Authenticate`,
/// otherwise browsers will not prompt for credentials or retry.
#[tokio::test]
async fn test_proxy_authorization_missing_returns_407() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		Some("proxy".to_string()),
		Mode::Strict,
		proxy_authorization_location(),
	);

	let mut req = ::http::Request::builder()
		.method(::http::Method::CONNECT)
		.uri("example.com:443")
		.body(crate::http::Body::empty())
		.unwrap();

	let err = auth.verify(&mut req).await.expect_err("should reject");
	let resp = err.into_response_with_grpc(false);
	assert_eq!(
		resp.status(),
		::http::StatusCode::PROXY_AUTHENTICATION_REQUIRED
	);
	assert_eq!(
		resp
			.headers()
			.get(::http::header::PROXY_AUTHENTICATE)
			.unwrap(),
		"Basic realm=\"proxy\""
	);
	assert!(
		resp
			.headers()
			.get(::http::header::WWW_AUTHENTICATE)
			.is_none()
	);
}

#[tokio::test]
async fn test_proxy_authorization_invalid_returns_407() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		proxy_authorization_location(),
	);

	let mut req = ::http::Request::builder()
		.method(::http::Method::CONNECT)
		.uri("example.com:443")
		// testuser:wrongpass
		.header("Proxy-Authorization", "Basic dGVzdHVzZXI6d3JvbmdwYXNz")
		.body(crate::http::Body::empty())
		.unwrap();

	let err = auth.verify(&mut req).await.expect_err("should reject");
	let resp = err.into_response_with_grpc(false);
	assert_eq!(
		resp.status(),
		::http::StatusCode::PROXY_AUTHENTICATION_REQUIRED
	);
	assert_eq!(
		resp
			.headers()
			.get(::http::header::PROXY_AUTHENTICATE)
			.unwrap(),
		"Basic realm=\"Restricted\""
	);
}

#[tokio::test]
async fn test_proxy_authorization_valid_credentials() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		proxy_authorization_location(),
	);

	let mut req = ::http::Request::builder()
		.method(::http::Method::CONNECT)
		.uri("example.com:443")
		// testuser:test123
		.header("Proxy-Authorization", "Basic dGVzdHVzZXI6dGVzdDEyMw==")
		.body(crate::http::Body::empty())
		.unwrap();

	let _ = crate::test_helpers::test_policy(&auth, &mut req)
		.await
		.expect("basic auth should validate");
	assert!(req.extensions().get::<Claims>().is_some());
	// The credential is consumed by the policy and must not survive into the upstream request.
	assert!(
		req
			.headers()
			.get(::http::header::PROXY_AUTHORIZATION)
			.is_none()
	);
}

/// Ordinary API requests must keep the existing 401 + `WWW-Authenticate` behavior.
#[tokio::test]
async fn test_ordinary_request_still_returns_401() {
	let auth = BasicAuthentication::new(
		&create_test_htpasswd(),
		None,
		Mode::Strict,
		super::default_authorization_location(),
	);

	let mut req = ::http::Request::builder()
		.uri("http://example.com")
		.body(crate::http::Body::empty())
		.unwrap();

	let err = auth.verify(&mut req).await.expect_err("should reject");
	let resp = err.into_response_with_grpc(false);
	assert_eq!(resp.status(), ::http::StatusCode::UNAUTHORIZED);
	assert_eq!(
		resp
			.headers()
			.get(::http::header::WWW_AUTHENTICATE)
			.unwrap(),
		"Basic realm=\"Restricted\""
	);
	assert!(
		resp
			.headers()
			.get(::http::header::PROXY_AUTHENTICATE)
			.is_none()
	);
}

#[test]
fn test_missing_mode_defaults_to_strict() {
	let local: LocalBasicAuth = serde_json::from_value(serde_json::json!({
		"htpasswd": create_test_htpasswd()
	}))
	.unwrap();
	assert_eq!(local.mode, Mode::Strict);
}
