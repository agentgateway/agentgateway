use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cel::{ContextBuilder, Executor};
use crate::proxy::ProxyError;
use crate::proxy::dtrace::{
	self, AuthorizationResult as TraceAuthorizationResult, AuthorizationRuleMode,
	AuthorizationRuleResult,
};
use crate::*;

#[derive(Clone, Debug, Serialize)]
pub struct HTTPAuthorizationSet(RuleSets);

impl HTTPAuthorizationSet {
	pub fn new(rs: RuleSets) -> Self {
		Self(rs)
	}
	pub fn merge(self, other: Self) -> Self {
		Self(self.0.merge(other.0))
	}
	pub fn expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self.0.expressions()
	}
	pub fn apply(&self, req: &http::Request) -> anyhow::Result<()> {
		tracing::debug!(info=?http::DebugExtensions(req), "Checking HTTP request");
		let exec = cel::Executor::new_request(req);
		let allowed = self.0.validate(&exec);
		if !allowed {
			anyhow::bail!("HTTP authorization denied");
		}
		Ok(())
	}
}

impl crate::store::RequestPolicyTrait for HTTPAuthorizationSet {
	async fn apply(
		&self,
		_client: &crate::proxy::httpproxy::PolicyClient,
		_log: &mut crate::telemetry::log::RequestLog,
		req: &mut http::Request,
	) -> Result<http::PolicyResponse, ProxyError> {
		self
			.apply(req)
			.map_err(|_| ProxyError::AuthorizationFailed)?;
		Ok(http::PolicyResponse::default())
	}

	fn expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self.0.expressions()
	}
}

impl crate::store::BackendPolicyTrait for HTTPAuthorizationSet {
	async fn apply(
		&self,
		_client: &crate::proxy::httpproxy::PolicyClient,
		_log: &mut Option<&mut crate::telemetry::log::RequestLog>,
		req: &mut http::Request,
	) -> Result<http::PolicyResponse, ProxyError> {
		self
			.apply(req)
			.map_err(|_| ProxyError::AuthorizationFailed)?;
		Ok(http::PolicyResponse::default())
	}

	fn expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self.0.expressions()
	}
}

#[derive(Clone, Debug, Serialize)]
pub struct NetworkAuthorizationSet(RuleSets);

impl NetworkAuthorizationSet {
	pub fn new(rs: RuleSets) -> Self {
		Self(rs)
	}

	pub fn apply(&self, exec: &Executor<'_>) -> Result<(), ProxyError> {
		let allowed = self.0.validate(exec);
		if !allowed {
			Err(ProxyError::AuthorizationFailed)
		} else {
			Ok(())
		}
	}

	pub fn register(&self, cel: &mut ContextBuilder) {
		self.0.register(cel);
	}

	pub fn merge_rule_set(&mut self, rule_set: RuleSet) {
		self.0.0.push(Arc::new(rule_set));
	}
}

#[apply(schema!)]
pub struct RuleSet {
	/// CEL authorization rules to evaluate for a request.
	#[serde(serialize_with = "se_policies", deserialize_with = "de_policies")]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<RuleSerde>"))]
	pub rules: PolicySet,
}

#[derive(Clone, Debug, Default)]
pub struct PolicySet {
	allow: Vec<Arc<cel::Expression>>,
	deny: Vec<Arc<cel::Expression>>,
	require: Vec<Arc<cel::Expression>>,
}

#[derive(Clone, Debug)]
pub enum Policy {
	Allow(Arc<cel::Expression>),
	Deny(Arc<cel::Expression>),
	Require(Arc<cel::Expression>),
}

#[apply(schema!)]
#[serde(untagged)]
enum RuleSerde {
	Object {
		#[serde(flatten)]
		rule: RuleTypeSerde,
	},
	PlainString(String),
}

#[apply(schema!)]
enum RuleTypeSerde {
	/// Allow the request when this CEL expression is true.
	Allow(String),
	/// Deny the request when this CEL expression is true. This mode is not
	/// recommended because expression failures fail to deny; prefer `Allow` or
	/// `Require`. If used, design expressions defensively against evaluation errors.
	Deny(String),
	/// Require this CEL expression to be true.
	Require(String),
}

impl PolicySet {
	pub fn new(
		allow: Vec<Arc<cel::Expression>>,
		deny: Vec<Arc<cel::Expression>>,
		require: Vec<Arc<cel::Expression>>,
	) -> Self {
		Self {
			allow,
			deny,
			require,
		}
	}
}

pub fn se_policies<S: Serializer>(t: &PolicySet, serializer: S) -> Result<S::Ok, S::Error> {
	let len = usize::from(!t.allow.is_empty())
		+ usize::from(!t.deny.is_empty())
		+ usize::from(!t.require.is_empty());
	let mut m = serializer.serialize_map(Some(len))?;
	if !t.allow.is_empty() {
		m.serialize_entry("allow", &t.allow)?;
	}
	if !t.deny.is_empty() {
		m.serialize_entry("deny", &t.deny)?;
	}
	if !t.require.is_empty() {
		m.serialize_entry("require", &t.require)?;
	}
	m.end()
}

pub fn de_policies<'de: 'a, 'a, D>(deserializer: D) -> Result<PolicySet, D::Error>
where
	D: Deserializer<'de>,
{
	let raw = Vec::<RuleSerde>::deserialize(deserializer)?;
	let mut res = PolicySet {
		allow: vec![],
		deny: vec![],
		require: vec![],
	};
	for r in raw {
		match r {
			RuleSerde::Object {
				rule: RuleTypeSerde::Allow(allow),
			}
			| RuleSerde::PlainString(allow) => res.allow.push(
				cel::Expression::new_strict(&allow)
					.map(Arc::new)
					.map_err(|e| serde::de::Error::custom(e.to_string()))?,
			),
			RuleSerde::Object {
				rule: RuleTypeSerde::Deny(deny),
			} => res.deny.push(
				cel::Expression::new_strict(deny)
					.map(Arc::new)
					.map_err(|e| serde::de::Error::custom(e.to_string()))?,
			),
			RuleSerde::Object {
				rule: RuleTypeSerde::Require(require),
			} => res.require.push(
				cel::Expression::new_strict(require)
					.map(Arc::new)
					.map_err(|e| serde::de::Error::custom(e.to_string()))?,
			),
		};
	}
	Ok(res)
}

#[apply(schema!)]
pub struct RuleSets(Vec<Arc<RuleSet>>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AuthorizationDecision {
	NotConfigured,
	DefaultAllow,
	DefaultDeny,
	// Rule decisions carry the effective rule-set index and the index within that mode.
	Allow(usize, usize),
	Deny(usize, usize),
	RequireFailed(usize, usize),
}

impl AuthorizationDecision {
	pub(crate) fn allowed(self) -> bool {
		matches!(
			self,
			Self::NotConfigured | Self::DefaultAllow | Self::Allow(..)
		)
	}

	pub(crate) fn outcome(self) -> &'static str {
		match self {
			Self::NotConfigured => "not_configured",
			Self::DefaultAllow | Self::Allow(..) => "allow",
			Self::DefaultDeny | Self::Deny(..) | Self::RequireFailed(..) => "deny",
		}
	}

	pub(crate) fn rule_id(self) -> Option<String> {
		let (set, mode, rule) = match self {
			Self::Allow(set, rule) => (set, "allow", rule),
			Self::Deny(set, rule) => (set, "deny", rule),
			Self::RequireFailed(set, rule) => (set, "require", rule),
			_ => return None,
		};
		Some(format!("ruleSet[{set}].{mode}[{rule}]"))
	}
}

impl From<Vec<RuleSet>> for RuleSets {
	fn from(value: Vec<RuleSet>) -> Self {
		Self(value.into_iter().map(Arc::new).collect())
	}
}

impl RuleSets {
	pub fn from_arcs(value: Vec<Arc<RuleSet>>) -> Self {
		Self(value)
	}

	/// Combine two sets so both apply: a deny in either denies, all requires must
	/// hold, and allow rules are OR'd across both.
	pub fn merge(mut self, other: Self) -> Self {
		self.0.extend(other.0);
		self
	}
}

impl RuleSets {
	pub fn register(&self, ctx: &mut ContextBuilder) {
		for expr in self.expressions() {
			ctx.register_expression(expr);
		}
	}
	fn expressions(&self) -> impl Iterator<Item = &cel::Expression> {
		self.0.iter().flat_map(|rule_set| {
			rule_set
				.rules
				.allow
				.iter()
				.chain(rule_set.rules.deny.iter())
				.chain(rule_set.rules.require.iter())
				.map(|rule| rule.as_ref())
		})
	}
	pub(crate) fn has_rules(&self) -> bool {
		self.0.iter().any(|r| r.has_rules())
	}
	pub fn validate(&self, exec: &Executor) -> bool {
		self.evaluate(exec).allowed()
	}

	pub(crate) fn evaluate(&self, exec: &Executor) -> AuthorizationDecision {
		let rule_sets = &self.0;
		let decision = if !self.has_rules() {
			AuthorizationDecision::NotConfigured
		} else if let Some((set, rule)) = self.find_rule(exec, |p| &p.deny, true) {
			AuthorizationDecision::Deny(set, rule)
		} else if let Some((set, rule)) = self.find_rule(exec, |p| &p.require, false) {
			AuthorizationDecision::RequireFailed(set, rule)
		} else if let Some((set, rule)) = self.find_rule(exec, |p| &p.allow, true) {
			AuthorizationDecision::Allow(set, rule)
		} else if rule_sets.iter().any(|r| r.has_allow_rules()) {
			AuthorizationDecision::DefaultDeny
		} else {
			AuthorizationDecision::DefaultAllow
		};

		dtrace::trace(|trace| {
			// Re-evaluate the rules for diagnostics. Note we do not short-circuit here.
			let mut rules = Vec::new();

			for rule_set in rule_sets {
				for rule in &rule_set.rules.allow {
					rules.push(AuthorizationRuleResult {
						name: rule.original_expression.clone(),
						matched: exec.eval_bool(rule.as_ref()),
						mode: AuthorizationRuleMode::Allow,
					});
				}
				for rule in &rule_set.rules.deny {
					rules.push(AuthorizationRuleResult {
						name: rule.original_expression.clone(),
						matched: exec.eval_bool(rule.as_ref()),
						mode: AuthorizationRuleMode::Deny,
					});
				}
				for rule in &rule_set.rules.require {
					rules.push(AuthorizationRuleResult {
						name: rule.original_expression.clone(),
						matched: exec.eval_bool(rule.as_ref()),
						mode: AuthorizationRuleMode::Require,
					});
				}
			}

			trace.authorization_result(
				rules,
				if decision.allowed() {
					TraceAuthorizationResult::Allow
				} else {
					TraceAuthorizationResult::Deny
				},
			)
		});

		decision
	}

	fn find_rule(
		&self,
		exec: &Executor,
		rules: impl Fn(&PolicySet) -> &[Arc<cel::Expression>],
		expected: bool,
	) -> Option<(usize, usize)> {
		self.0.iter().enumerate().find_map(|(set, policy)| {
			first_rule(rules(&policy.rules), exec, expected).map(|rule| (set, rule))
		})
	}

	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}
}

fn first_rule(rules: &[Arc<cel::Expression>], exec: &Executor, expected: bool) -> Option<usize> {
	rules
		.iter()
		.position(|rule| exec.eval_bool(rule.as_ref()) == expected)
}

impl RuleSet {
	pub fn new(rules: PolicySet) -> Self {
		Self { rules }
	}

	pub fn has_rules(&self) -> bool {
		!self.rules.allow.is_empty() || !self.rules.deny.is_empty() || !self.rules.require.is_empty()
	}

	pub fn has_allow_rules(&self) -> bool {
		!self.rules.allow.is_empty()
	}
	pub fn denies(&self, exec: &cel::Executor) -> bool {
		first_rule(&self.rules.deny, exec, true).is_some()
	}

	pub fn allows(&self, exec: &cel::Executor) -> bool {
		first_rule(&self.rules.allow, exec, true).is_some()
	}

	pub fn all_requires_match(&self, exec: &cel::Executor) -> bool {
		first_rule(&self.rules.require, exec, false).is_none()
	}
}

#[cfg(any(test, feature = "internal_benches"))]
#[path = "authorization_tests.rs"]
mod tests;
