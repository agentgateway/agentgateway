import { useMemo } from 'react';

import { type ConfigResource, settingsBySource } from '@/api/configResourcesApi';
import {
	blocksAnonymous,
	type FeatureSettings,
	featureListenerRefs,
	gatewayTargets,
	type HttpListener
} from '@/credentialDisplay';
import type { AuthCredential } from '@/gateway-config';
import { useConfigResourcesByKind, useRawGatewayConfig, useRuntimeInfo } from '@/hooks';

export type FeatureKey = 'ui' | 'llm' | 'mcp';
export type Feature = {
	key: FeatureKey;
	kind: 'ui.policy' | 'llm.policy' | 'mcp.policy';
	listenerRefs: string[];
	listeners: HttpListener[];
	saved: AuthCredential[];
	requirement?: ConfigResource;
	// The feature's own policies, which can also identify callers (for example LLM virtual keys).
	policies: Record<string, unknown>;
};

export function useAuthentication() {
	const runtime = useRuntimeInfo();
	const config = runtime.data?.config;
	const rawConfig = useRawGatewayConfig({ enabled: !!config?.ui || !!config?.binds });
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway');
	const llmSettings = useConfigResourcesByKind('llm.settings', { enabled: !!config?.llm });
	const mcpSettings = useConfigResourcesByKind('mcp.settings', { enabled: !!config?.mcp });
	const uiPolicyQuery = useConfigResourcesByKind('ui.policy', { enabled: !!config?.ui });
	const llmPolicyQuery = useConfigResourcesByKind('llm.policy', { enabled: !!config?.llm });
	const mcpPolicyQuery = useConfigResourcesByKind('mcp.policy', { enabled: !!config?.mcp });
	const targets = useMemo(() => gatewayTargets(gatewayQuery.data?.resources), [gatewayQuery.data]);

	const features = useMemo(() => {
		const raw = rawConfig.data;
		const llm = settingsBySource(llmSettings.data?.resources).merged;
		const mcp = settingsBySource(mcpSettings.data?.resources).merged;

		const list: Feature[] = [];
		const add = (
			key: FeatureKey,
			kind: Feature['kind'],
			settings: FeatureSettings,
			resources: ConfigResource[] | undefined
		) => {
			const policies = Object.fromEntries(
				(resources ?? []).map(resource => [resource.id, resource.value])
			);
			const requirement = resources?.find(row => row.id === 'requireAuthentication');
			const saved = requirement?.value;
			const listenerRefs = featureListenerRefs(settings, targets);
			list.push({
				key,
				kind,
				listenerRefs,
				listeners: listenerRefs
					.filter(ref => Object.hasOwn(targets, ref))
					.map(ref => targets[ref].listener),
				requirement,
				saved: Array.isArray(saved) ? (saved as AuthCredential[]) : [],
				policies
			});
		};
		if (config?.llm) {
			add('llm', 'llm.policy', llm, llmPolicyQuery.data?.resources);
		}
		if (config?.mcp) {
			add(
				'mcp',
				'mcp.policy',
				mcp,
				// Only the shared MCP policies; per-endpoint ones are scoped `/path:name`.
				mcpPolicyQuery.data?.resources.filter(resource => !resource.id.startsWith('/'))
			);
		}
		// Apply UI changes last because they may require sign-in on the next request.
		if (config?.ui)
			add('ui', 'ui.policy', { gateways: raw?.ui?.gateways }, uiPolicyQuery.data?.resources);
		return list;
	}, [
		config,
		llmSettings.data,
		mcpSettings.data,
		rawConfig.data,
		targets,
		uiPolicyQuery.data,
		llmPolicyQuery.data,
		mcpPolicyQuery.data
	]);

	const queries = [
		runtime,
		gatewayQuery,
		rawConfig,
		llmSettings,
		mcpSettings,
		llmPolicyQuery,
		uiPolicyQuery,
		mcpPolicyQuery
	];

	return {
		runtime,
		llmPolicyQuery,
		uiPolicies: uiPolicyQuery.data?.resources,
		gatewayRows: gatewayQuery.data?.resources,
		mcpPolicies: mcpPolicyQuery.data?.resources ?? [],
		config: rawConfig.data,
		targets,
		features,
		loading: queries.some(query => query.isLoading),
		unavailable:
			!config ||
			queries.some(query => query.isError) ||
			features.some(feature => feature.listenerRefs.length !== feature.listeners.length)
	};
}

const policyCredentials: Record<string, AuthCredential> = {
	oidc: 'oidc',
	apiKey: 'apiKey',
	mcpAuthentication: 'jwtAuth',
	jwtAuth: 'jwtAuth',
	basicAuth: 'basicAuth'
};

/**
 * What a request to the feature must carry: every credential in `all`, and one of `any`.
 */
export function featureAccess(feature: Feature, accepts = feature.saved) {
	const listeners = feature.listeners as Array<Record<string, unknown>>;
	const all = new Set<AuthCredential>();
	let mixed = false;
	for (const [key, credential] of Object.entries(policyCredentials)) {
		if (blocksAnonymous(key, feature.policies[key])) {
			all.add(credential);
			continue;
		}
		const required = listeners.filter(listener => blocksAnonymous(key, listener[key])).length;
		if (required && required === listeners.length) all.add(credential);
		else if (required && !(accepts.length === 1 && accepts[0] === credential)) mixed = true;
	}
	const authorization = [feature.policies, ...listeners].some(
		policy => policy.extAuthz || policy.authorization
	);
	return {
		all: [...all],
		any: accepts.some(credential => all.has(credential)) ? [] : accepts,
		mixed,
		authorization
	};
}
