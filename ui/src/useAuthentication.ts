import { useMemo } from 'react';

import { settingsBySource } from '@/api/configResourcesApi';
import type { AuthCredential } from '@/gateway-config';
import { useConfigResourcesByKind, useRawGatewayConfig, useRuntimeInfo } from '@/hooks';
import { trafficGatewayMap } from '@/traffic';

export type FeatureKey = 'ui' | 'llm' | 'mcp';
export type Feature = {
	key: FeatureKey;
	kind: 'ui.policy' | 'llm.policy' | 'mcp.policy';
	gateway?: string;
	saved: AuthCredential[];
	// The feature's own policies, which can also identify callers (for example LLM virtual keys).
	policies: Record<string, unknown>;
	gatewayRefs: string[];
};

export function useAuthentication() {
	const runtime = useRuntimeInfo();
	const config = runtime.data?.config;
	const rawConfig = useRawGatewayConfig({ enabled: !!config?.ui });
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

	const features = useMemo(() => {
		const raw = rawConfig.data;
		const llm = settingsBySource(llmSettings.data?.resources).merged;
		const mcp = settingsBySource(mcpSettings.data?.resources).merged;

		const list: Feature[] = [];
		const add = (
			key: FeatureKey,
			kind: Feature['kind'],
			gatewayRefs: string | string[] | undefined,
			resources: Array<{ id: string; value: unknown }> | undefined,
			implicit = true
		) => {
			const policies = Object.fromEntries(
				(resources ?? []).map(resource => [resource.id, resource.value])
			);
			const saved = policies.requireAuthentication;
			let refs = typeof gatewayRefs === 'string' ? [gatewayRefs] : (gatewayRefs ?? []);
			if (!refs.length && implicit && gateways.default) refs = ['default'];
			list.push({
				key,
				kind,
				gateway: refs[0]?.split('/')[0],
				gatewayRefs: refs,
				saved: Array.isArray(saved) ? (saved as AuthCredential[]) : [],
				policies
			});
		};
		if (config?.ui) add('ui', 'ui.policy', raw?.ui?.gateways, uiPolicyQuery.data?.resources);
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
		return list;
	}, [
		config,
		llmSettings.data,
		mcpSettings.data,
		rawConfig.data,
		gateways,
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
		config: rawConfig.data,
		gateways,
		features,
		loading: queries.some(query => query.isLoading),
		unavailable: !config || queries.some(query => query.isError)
	};
}
