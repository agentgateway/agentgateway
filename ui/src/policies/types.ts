import type {
	LocalBackendPolicies,
	LocalFrontendPolicies,
	LocalMcpAuthentication,
	McpGuardrails
} from '@/gateway-config';
import type {
	ExtAuthzPolicy,
	ExtProcPolicy,
	JwtPolicy as GeneratedJwtPolicy,
	LlmPolicy,
	LocalRateLimitPolicy,
	OidcPolicy,
	RemoteRateLimitPolicy,
	SimpleLocalRateLimitPolicy,
	TrafficRoutePolicy,
	TransformationPolicy,
	TransformPolicy
} from '@/types';

export type PolicyKey = (
	| keyof LlmPolicy
	| keyof TrafficRoutePolicy
	| keyof LocalFrontendPolicies
	| keyof LocalBackendPolicies
) &
	string;

export type JwtPolicy = GeneratedJwtPolicy;
export type LocalRateLimitConfig = LocalRateLimitPolicy;
export type LocalRateLimitDraft = SimpleLocalRateLimitPolicy;
export type RemoteRateLimitDraft = RemoteRateLimitPolicy;

export type AuthorizationDraft = {
	rules: Array<string | { allow?: string; deny?: string; require?: string }>;
};

export type TargetDraft = { host: string; policies: unknown };

export type TransformationDraft = TransformationPolicy;
export type TransformDraft = TransformPolicy;
export type ExtAuthzDraft = ExtAuthzPolicy;
export type ExtProcDraft = ExtProcPolicy;
export type OidcDraft = OidcPolicy;
export type McpAuthenticationDraft = Partial<LocalMcpAuthentication>;
export type McpGuardrailsDraft = Partial<McpGuardrails>;

export type SchemaNode = {
	$ref?: string;
	anyOf?: SchemaNode[];
	oneOf?: SchemaNode[];
	type?: string | string[];
	const?: unknown;
	enum?: unknown[];
	default?: unknown;
	description?: string;
	properties?: Record<string, SchemaNode>;
	items?: SchemaNode;
};
