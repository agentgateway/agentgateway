package agentgateway

// Configures CEL-based authorization.
type Authorization struct {
	// CEL expressions evaluated for this authorization rule.
	// +required
	Policy AuthorizationPolicy `json:"policy"`

	// Action for the rule's expressions. Any matching `Deny` rejects, and every `Require` must
	// match. If any `Allow` expressions exist, at least one must match. Defaults to `Allow`.
	// Prefer `Allow` or `Require` because evaluation errors in `Deny` expressions fail to deny.
	// +optional
	Action AuthorizationPolicyAction `json:"action,omitempty"`
}

// A Common Expression Language (CEL) expression.
// +kubebuilder:validation:MinLength=1
// +kubebuilder:validation:MaxLength=16384
// +k8s:deepcopy-gen=false
type CELExpression string

// Defines CEL expressions for a single authorization rule.
type AuthorizationPolicy struct {
	// CEL expressions, each evaluated independently with this rule's
	// `action`. For `Allow` and `Deny`, any single matching expression
	// applies the action; for `Require`, every expression must match.
	//
	// +kubebuilder:validation:MinItems=1
	// +kubebuilder:validation:MaxItems=256
	// +required
	// +listType=atomic
	MatchExpressions []CELExpression `json:"matchExpressions"`
}

// AuthorizationPolicyAction defines the action to take when the
// `RBACPolicies` matches.
// +k8s:enum
type AuthorizationPolicyAction string

const (
	// AuthorizationPolicyActionAllow defines the action to take when the
	// `RBACPolicies` matches.
	AuthorizationPolicyActionAllow AuthorizationPolicyAction = "Allow"
	// AuthorizationPolicyActionDeny denies the action to take when the
	// `RBACPolicies` matches.
	AuthorizationPolicyActionDeny AuthorizationPolicyAction = "Deny"
	// AuthorizationPolicyActionRequire requires the action to take when the RBACPolicies matches.
	AuthorizationPolicyActionRequire AuthorizationPolicyAction = "Require"
)
