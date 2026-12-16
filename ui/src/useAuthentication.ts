import { useMemo } from 'react';

import { type ConfigResource, settingsBySource } from '@/api/configResourcesApi';
import { blocksAnonymous, httpListeners } from '@/credentialDisplay';
import type { AuthCredential } from '@/gateway-config';
import { useConfigResourcesByKind, useRawGatewayConfig, useRuntimeInfo } from '@/hooks';
import { trafficGatewayMap } from '@/traffic';

export type FeatureKey = 'ui' | 'llm' | 'mcp';
export type Feature = {
	key: FeatureKey;
	kind: 'ui.policy' | 'llm.policy' | 'mcp.policy';
	listenerRefs: string[];
	listeners: ReturnType<typeof httpListeners>;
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
	const gateways = useMemo(
		() => trafficGatewayMap(gatewayQuery.data?.resources),
		[gatewayQuery.data]
	);

	const targets = useMemo(() => {
		const entries = Object.entries(gateways).flatMap(([name, gateway]) =>
			httpListeners(gateway).map(listener => {
				const index = gateway.listeners?.indexOf(listener) ?? -1;
				const ref =
					index < 0 ? name : `${name}/${gateway.listeners?.[index].name ?? `listener${index}`}`;
				return [ref, { name, gateway, index, listener }] as const;
			})
		);
		return Object.fromEntries(entries);
	}, [gateways]);

	const features = useMemo(() => {
		const raw = rawConfig.data;
		const llm = settingsBySource(llmSettings.data?.resources).merged;
		const mcp = settingsBySource(mcpSettings.data?.resources).merged;

		const list: Feature[] = [];
		const add = (
			key: FeatureKey,
			kind: Feature['kind'],
			gatewayRefs: string | string[] | undefined,
			resources: ConfigResource[] | undefined,
			implicit = true
		) => {
			const policies = Object.fromEntries(
				(resources ?? []).map(resource => [resource.id, resource.value])
			);
			const requirement = resources?.find(row => row.id === 'requireAuthentication');
			const saved = requirement?.value;
			let refs = typeof gatewayRefs === 'string' ? [gatewayRefs] : (gatewayRefs ?? []);
			if (!refs.length && implicit && gateways.default) refs = ['default'];
			const listenerRefs = Object.keys(targets).filter(
				ref => refs.includes(ref) || refs.includes(targets[ref].name)
			);
			list.push({
				key,
				kind,
				listenerRefs,
				listeners: listenerRefs.map(ref => targets[ref].listener),
				requirement,
				saved: Array.isArray(saved) ? (saved as AuthCredential[]) : [],
				policies
			});
		};
		if (config?.llm) {
			add(
				'llm',
				'llm.policy',
				llm.gateways,
				llmPolicyQuery.data?.resources,
				llm.port == null && !llm.tls
			);
		}
		if (config?.mcp) {
			add(
				'mcp',
				'mcp.policy',
				mcp.gateways,
				// Only the shared MCP policies; per-endpoint ones are scoped `/path:name`.
				mcpPolicyQuery.data?.resources.filter(resource => !resource.id.startsWith('/')),
				mcp.port == null
			);
		}
		// Apply UI changes last because they may require sign-in on the next request.
		if (config?.ui) add('ui', 'ui.policy', raw?.ui?.gateways, uiPolicyQuery.data?.resources);
		return list;
	}, [
		config,
		llmSettings.data,
		mcpSettings.data,
		rawConfig.data,
		gateways,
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
		uiPolicies: uiPolicyQuery.data?.resources,
		gatewayRows: gatewayQuery.data?.resources,
		mcpPolicies: mcpPolicyQuery.data?.resources ?? [],
		config: rawConfig.data,
		targets,
		features,
		loading: queries.some(query => query.isLoading),
		unavailable: !config || queries.some(query => query.isError)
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
 * What a request to the feature must carry: every credential in `all`, and one of `any`. Both empty
 * means the feature is open to anyone.
 */
export function featureAccess(feature: Feature, accepts = feature.saved) {
	const listeners = feature.listeners as Array<Record<string, unknown>>;
	const all = new Set<AuthCredential>();
	for (const [key, credential] of Object.entries(policyCredentials)) {
		const gatewayWide =
			key !== 'mcpAuthentication' &&
			listeners.length > 0 &&
			listeners.every(listener => blocksAnonymous(key, listener[key]));
		if (gatewayWide || blocksAnonymous(key, feature.policies[key])) all.add(credential);
	}
	return { all: [...all], any: accepts.filter(credential => !all.has(credential)) };
}
