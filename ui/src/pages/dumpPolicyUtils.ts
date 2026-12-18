export type TargetedPolicy = {
	key: string;
	name?: { kind?: string; namespace?: string; name?: string } | null;
	target?: unknown;
	policy?: unknown;
	inheritance?: unknown;
	[key: string]: unknown;
};

export type PolicyTargetKind = 'Gateway' | 'Route' | 'Backend' | 'ListenerSet' | 'Other';

export type PolicyFilters = {
	search: string;
	namespaces: string[];
	types: string[];
	targetKinds: PolicyTargetKind[];
};

export const emptyPolicyFilters: PolicyFilters = {
	search: '',
	namespaces: [],
	types: [],
	targetKinds: []
};

export function isTargetedPolicy(value: unknown): value is TargetedPolicy {
	return Boolean(
		value && typeof value === 'object' && typeof (value as { key?: unknown }).key === 'string'
	);
}

export function policyName(policy: TargetedPolicy) {
	return policy.name ? `${policy.name.namespace}/${policy.name.name}` : policy.key;
}

/** The namespace of the resource the policy came from, or null when the dump has no name for it. */
export function policyNamespace(policy: TargetedPolicy) {
	return policy.name?.namespace || null;
}

export function policyInheritanceLabel(value: unknown) {
	return typeof value === 'string' && value ? value : 'default';
}

export function policyTypeLabel(policy: unknown) {
	if (!policy || typeof policy !== 'object') return 'policy';
	const record = policy as Record<string, unknown>;
	const outer = firstPolicyKey(record);
	if (!outer) return 'policy';
	const inner = record[outer];
	if (inner && typeof inner === 'object') {
		const child = firstPolicyKey(inner as Record<string, unknown>);
		return child ?? outer;
	}
	return outer;
}

function firstPolicyKey(record: Record<string, unknown>) {
	return Object.keys(record).find(key => !policyMetadataKeys.has(key));
}

const policyMetadataKeys = new Set(['phase', 'inheritance']);

export function policyTargetKind(target: unknown): PolicyTargetKind {
	if (!target || typeof target !== 'object') return 'Other';
	const record = target as Record<string, unknown>;
	if ('gateway' in record) return 'Gateway';
	if ('route' in record) return 'Route';
	if ('backend' in record) return 'Backend';
	if ('listenerSet' in record) return 'ListenerSet';
	return 'Other';
}

export function policyTargetLabel(target: unknown) {
	if (!target || typeof target !== 'object') return 'unknown target';
	const record = target as Record<string, unknown>;
	if ('gateway' in record) return gatewayTargetLabel(record.gateway);
	if ('route' in record) return routeTargetLabel(record.route);
	if ('backend' in record) return backendTargetLabel(record.backend);
	if ('listenerSet' in record) return listenerSetTargetLabel(record.listenerSet);
	return 'target';
}

function gatewayTargetLabel(value: unknown) {
	const gateway = value as {
		gatewayName?: string;
		gatewayNamespace?: string;
		listenerName?: string | null;
	} | null;
	if (!gateway) return 'Gateway';
	const listener = gateway.listenerName ? ` · ${gateway.listenerName}` : '';
	return `Gateway ${gateway.gatewayNamespace ?? 'default'}/${gateway.gatewayName ?? 'gateway'}${listener}`;
}

function routeTargetLabel(value: unknown) {
	const route = value as {
		namespace?: string;
		name?: string;
		ruleName?: string | null;
		kind?: string | null;
	} | null;
	if (!route) return 'Route';
	const kind = route.kind ? `${route.kind} ` : 'Route ';
	const rule = route.ruleName ? ` · ${route.ruleName}` : '';
	return `${kind}${route.namespace ?? 'default'}/${route.name ?? 'route'}${rule}`;
}

function backendTargetLabel(value: unknown) {
	if (typeof value === 'string') return `Backend ${value}`;
	if (!value || typeof value !== 'object') return 'Backend';
	const backend = value as Record<string, unknown>;
	if ('backend' in backend) {
		const named = backend.backend as {
			namespace?: string;
			name?: string;
			section?: string | null;
		} | null;
		const section = named?.section ? ` · ${named.section}` : '';
		return `Backend ${named?.namespace ?? 'default'}/${named?.name ?? 'backend'}${section}`;
	}
	if ('service' in backend) {
		const service = backend.service as {
			namespace?: string;
			hostname?: string;
			port?: number | null;
		} | null;
		return `Service ${service?.namespace ?? 'default'}/${service?.hostname ?? 'service'}${service?.port ? `:${service.port}` : ''}`;
	}
	return 'Backend';
}

function listenerSetTargetLabel(value: unknown) {
	const listenerSet = value as {
		namespace?: string;
		name?: string;
		section?: string | null;
	} | null;
	if (!listenerSet) return 'ListenerSet';
	const section = listenerSet.section ? ` · ${listenerSet.section}` : '';
	return `ListenerSet ${listenerSet.namespace ?? 'default'}/${listenerSet.name ?? 'listener-set'}${section}`;
}

/** The values each filter can offer, taken from the policies in the dump and sorted by name. */
export function policyFilterOptions(policies: TargetedPolicy[]) {
	const namespaces = new Set<string>();
	const types = new Set<string>();
	const targetKinds = new Set<PolicyTargetKind>();
	for (const policy of policies) {
		const namespace = policyNamespace(policy);
		if (namespace) namespaces.add(namespace);
		types.add(policyTypeLabel(policy.policy));
		targetKinds.add(policyTargetKind(policy.target));
	}
	const sorted = <T extends string>(values: Set<T>) =>
		[...values].sort((left, right) => left.localeCompare(right));
	return {
		namespaces: sorted(namespaces),
		types: sorted(types),
		targetKinds: sorted(targetKinds)
	};
}

/**
 * Keeps the policies that pass every filter. An empty filter lets every policy through. The search
 * text matches the policy name, its key, its type and its target, ignoring case.
 */
export function filterPolicies(policies: TargetedPolicy[], filters: PolicyFilters) {
	const search = filters.search.trim().toLowerCase();
	return policies.filter(policy => {
		const namespace = policyNamespace(policy);
		if (filters.namespaces.length && (!namespace || !filters.namespaces.includes(namespace))) {
			return false;
		}
		const type = policyTypeLabel(policy.policy);
		if (filters.types.length && !filters.types.includes(type)) return false;
		if (
			filters.targetKinds.length &&
			!filters.targetKinds.includes(policyTargetKind(policy.target))
		) {
			return false;
		}
		if (!search) return true;
		return [policyName(policy), policy.key, type, policyTargetLabel(policy.target)].some(text =>
			text.toLowerCase().includes(search)
		);
	});
}

export function hasPolicyFilters(filters: PolicyFilters) {
	return Boolean(
		filters.search.trim() ||
			filters.namespaces.length ||
			filters.types.length ||
			filters.targetKinds.length
	);
}
