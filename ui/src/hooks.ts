import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useMemo, useState } from 'react';

import { ApiError } from '@/api/base';
import { getBudgetStatus } from '@/api/budgetsApi';
import {
	getConfig,
	getEffectiveConfig,
	getRawConfig,
	writeConfig,
	writeRawConfig
} from '@/api/configApi';
import { getConfigDump } from '@/api/configDumpApi';
import {
	type ConfigResourceKind,
	type ConfigResourceValue,
	deleteConfigResource,
	listConfigResources,
	listConfigResourcesByKind,
	type PolicyResourceKind,
	putConfigResources,
	updateConfigResource
} from '@/api/configResourcesApi';
import { getRuntimeInfo } from '@/api/runtimeApi';
import {
	cloneConfig,
	configWarnings,
	enableTrafficConfig,
	startupLlmConfig,
	startupMcpConfig
} from '@/config';
import { validateGatewayConfig } from '@/configValidation';
import { type McpServerEndpoint, mcpResourceId, mcpTargetEndpoints } from '@/mcp';
import type { CorsPolicy, GatewayConfig, LlmApiKeyPolicy, LlmConfig } from '@/types';

let hybridFileWriteOverride = false;

export function allowNextHybridFileWrite() {
	hybridFileWriteOverride = true;
}

export function takeHybridFileWriteOverride() {
	const active = hybridFileWriteOverride;
	hybridFileWriteOverride = false;
	return active;
}

export function useHybridFileWriteOverrideKeys() {
	const [active, setActive] = useState(false);
	useEffect(() => {
		const update = (event: KeyboardEvent) =>
			setActive((event.ctrlKey || event.metaKey) && event.shiftKey);
		const clear = () => setActive(false);
		window.addEventListener('keydown', update);
		window.addEventListener('keyup', update);
		window.addEventListener('blur', clear);
		return () => {
			window.removeEventListener('keydown', update);
			window.removeEventListener('keyup', update);
			window.removeEventListener('blur', clear);
		};
	}, []);
	return active;
}

/** Skips in-flight saves: a reset stops observing them, so a failure would never be shown. */
export function resetFinishedSaves(...saves: { isPending: boolean; reset: () => void }[]) {
	for (const save of saves) {
		if (!save.isPending) save.reset();
	}
}

export function useRawGatewayConfig(options?: { enabled?: boolean }) {
	return useQuery({
		queryKey: ['config'],
		queryFn: getConfig,
		enabled: options?.enabled ?? true,
		retry: false
	});
}

export function useRawConfigText(options?: { enabled?: boolean }) {
	return useQuery({
		queryKey: ['rawConfigText'],
		queryFn: getRawConfig,
		enabled: options?.enabled ?? true,
		retry: false
	});
}

export function useEffectiveGatewayConfig(options?: { enabled?: boolean }) {
	return useQuery({
		queryKey: ['effectiveConfig'],
		queryFn: getEffectiveConfig,
		enabled: options?.enabled ?? true,
		retry: false
	});
}

export function useRuntimeInfo() {
	return useQuery({
		queryKey: ['runtime'],
		queryFn: getRuntimeInfo,
		retry: false
	});
}

export function useConfigResources(options?: { enabled?: boolean }) {
	return useQuery({
		queryKey: ['configResources'],
		queryFn: listConfigResources,
		select: data => ({
			resources: data.resources.filter(resource => resource.source === 'database')
		}),
		enabled: options?.enabled ?? true,
		retry: false
	});
}

export function useConfigResourcesByKind<K extends ConfigResourceKind>(
	kind: K,
	options?: { enabled?: boolean }
) {
	const query = useQuery({
		queryKey: ['configResources', kind],
		queryFn: () => listConfigResourcesByKind(kind),
		enabled: options?.enabled ?? true,
		retry: false
	});
	// Access can be granted per kind. A refused kind is hidden rather than a failure of the page,
	// and is reported apart from the data so that hidden is never taken for empty.
	const forbidden = query.error instanceof ApiError && query.error.status === 403;
	return { ...query, forbidden, error: forbidden ? null : query.error };
}

/**
 * What a client needs to send requests to the LLM gateway. A hidden kind is left empty;
 * `modelsHidden` tells no visible models apart from no models.
 */
export function useLlmClientData(options?: { enabled?: boolean }) {
	const modelQuery = useConfigResourcesByKind('llm.model', options);
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel', options);
	const providerQuery = useConfigResourcesByKind('llm.provider', options);
	const apiKeyQuery = useConfigResourcesByKind('llm.apiKey', options);
	const models = useMemo(
		() => modelQuery.data?.resources.map(resource => resource.value) ?? [],
		[modelQuery.data]
	);
	const virtualModels = useMemo(
		() => virtualModelQuery.data?.resources.map(resource => resource.value) ?? [],
		[virtualModelQuery.data]
	);
	const providers = useMemo(
		() => providerQuery.data?.resources.map(resource => resource.value) ?? [],
		[providerQuery.data]
	);
	const apiKeys = useMemo(
		() => apiKeyQuery.data?.resources.map(resource => resource.value) ?? [],
		[apiKeyQuery.data]
	);
	const queries = [modelQuery, virtualModelQuery, providerQuery, apiKeyQuery];
	return {
		models,
		virtualModels,
		providers,
		apiKeys,
		modelsHidden: modelQuery.forbidden && virtualModelQuery.forbidden,
		isLoading: queries.some(query => query.isLoading),
		error: queries.find(query => query.error)?.error ?? null
	};
}

/** The MCP endpoints a client can connect to, and the CORS policy that applies to each. */
export function useMcpEndpoints() {
	const targetQuery = useConfigResourcesByKind('mcp.target');
	const policyQuery = useConfigResourcesByKind('mcp.policy');
	const endpoints = useMemo(
		() => mcpTargetEndpoints(targetQuery.data?.resources),
		[targetQuery.data]
	);
	const policies = policyQuery.data?.resources;
	/** Undefined until the policies have loaded, and when they are hidden. */
	function corsFor(endpoint: McpServerEndpoint | undefined) {
		if (!policies) return undefined;
		// An endpoint's own CORS policy replaces the shared one. It is found by the path clients
		// connect to: the /mcp endpoint can set one while its targets are the top-level ones.
		const ownId = endpoint && mcpResourceId('cors', endpoint.path);
		const own = policies.find(policy => policy.id === ownId);
		const resource = own ?? policies.find(policy => policy.id === 'cors');
		return {
			id: own?.id ?? 'cors',
			policy: resource?.value as CorsPolicy | undefined,
			fileOwned: resource?.source === 'file'
		};
	}
	return { endpoints, targetsHidden: targetQuery.forbidden, corsFor };
}

export function useLlmConfigData(options?: { enabled?: boolean }) {
	const enabled = options?.enabled ?? true;
	const rawConfig = useRawGatewayConfig({ enabled });
	const config = useEffectiveGatewayConfig({ enabled });
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const configResources = useConfigResources({ enabled: enabled && hybrid });
	const resources = configResources.data?.resources;
	const filePolicies = useMemo(
		() => rawConfig.data?.llm?.policies ?? {},
		[rawConfig.data?.llm?.policies]
	);
	const policies = (config.data?.llm?.policies ?? {}) as NonNullable<LlmConfig['policies']>;
	const models = useMemo(() => config.data?.llm?.models ?? [], [config.data?.llm?.models]);
	const virtualModels = useMemo(
		() => config.data?.llm?.virtualModels ?? [],
		[config.data?.llm?.virtualModels]
	);
	const providers = useMemo(() => config.data?.llm?.providers ?? [], [config.data?.llm?.providers]);
	const apiKeys = (policies.apiKey as LlmApiKeyPolicy | null | undefined)?.keys ?? [];
	const warnings = useMemo(
		() =>
			config.data
				? configWarnings(config.data, {
						models,
						policies
					})
				: [],
		[config.data, models, policies]
	);

	return {
		config,
		rawConfig,
		runtime,
		hybrid,
		configResources,
		resources,
		filePolicies,
		models,
		virtualModels,
		providers,
		policies,
		apiKeys,
		warnings,
		isLoading:
			config.isLoading || rawConfig.isLoading || runtime.isLoading || configResources.isLoading,
		error: config.error ?? rawConfig.error ?? runtime.error ?? configResources.error
	};
}

export function useMcpConfigData(options?: { enabled?: boolean }) {
	const enabled = options?.enabled ?? true;
	const rawConfig = useRawGatewayConfig({ enabled });
	const config = useEffectiveGatewayConfig({ enabled });
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const configResources = useConfigResources({ enabled: enabled && hybrid });
	const resources = configResources.data?.resources;
	return {
		rawConfig,
		resources,
		hybrid,
		data: config.data,
		isLoading:
			config.isLoading || rawConfig.isLoading || runtime.isLoading || configResources.isLoading,
		error: config.error ?? rawConfig.error ?? runtime.error ?? configResources.error
	};
}

export function useTrafficConfigData(options?: { enabled?: boolean }) {
	const enabled = options?.enabled ?? true;
	const config = useEffectiveGatewayConfig({ enabled });
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const configResources = useConfigResources({ enabled: enabled && hybrid });
	const resources = configResources.data?.resources;
	return {
		config,
		resources,
		hybrid,
		data: config.data,
		isLoading: config.isLoading || runtime.isLoading || configResources.isLoading,
		error: config.error ?? runtime.error ?? configResources.error
	};
}

export function useBudgetStatus(options?: { enabled?: boolean }) {
	return useQuery({
		queryKey: ['budgetStatus'],
		queryFn: getBudgetStatus,
		enabled: options?.enabled ?? true,
		refetchInterval: 15_000,
		retry: false
	});
}

export function useConfigDumpMode() {
	return useQuery({
		queryKey: ['config_dump_mode'],
		queryFn: async () => {
			try {
				const runtime = await getRuntimeInfo();
				if (runtime.ui.gatewayMode !== 'xds') return { mode: 'local' as const, dump: null };
				const dump = await getConfigDump();
				return { mode: 'dump' as const, dump };
			} catch {
				return { mode: 'local' as const, dump: null };
			}
		},
		retry: false,
		staleTime: 30_000
	});
}

async function requireWritableRuntime(queryClient: ReturnType<typeof useQueryClient>) {
	const runtime =
		queryClient.getQueryData<Awaited<ReturnType<typeof getRuntimeInfo>>>(['runtime']) ??
		(await getRuntimeInfo());
	if (runtime.ui.configStoreMode === 'readOnly') {
		throw new Error('The UI is configured as read-only.');
	}
	return runtime;
}

function invalidateConfigViews(queryClient: ReturnType<typeof useQueryClient>) {
	void queryClient.invalidateQueries({ queryKey: ['configResources'] });
	void queryClient.invalidateQueries({ queryKey: ['config'] });
	void queryClient.invalidateQueries({ queryKey: ['rawConfigText'] });
	void queryClient.invalidateQueries({ queryKey: ['effectiveConfig'] });
	void queryClient.invalidateQueries({ queryKey: ['runtime'] });
	void queryClient.invalidateQueries({ queryKey: ['config_dump'] });
	void queryClient.invalidateQueries({ queryKey: ['config_dump_mode'] });
}

async function requireWritableConfigFile(queryClient: ReturnType<typeof useQueryClient>) {
	const runtime = await requireWritableRuntime(queryClient);
	const overrideHybridFileWrite = takeHybridFileWriteOverride();
	if (runtime.ui.configStoreMode === 'hybrid' && !overrideHybridFileWrite) {
		throw new Error(
			'File configuration is read-only in hybrid mode. Copy the diff and update the configuration file directly.'
		);
	}
}

/** Writes the configuration file text verbatim, keeping comments and formatting. */
export function useUpdateRawConfig() {
	const queryClient = useQueryClient();
	return useMutation({
		mutationFn: async (text: string) => {
			await requireWritableConfigFile(queryClient);
			await writeRawConfig(text);
			return text;
		},
		onSuccess: text => {
			queryClient.setQueryData(['rawConfigText'], text);
			invalidateConfigViews(queryClient);
		}
	});
}

export function useUpdateConfig() {
	const queryClient = useQueryClient();
	return useMutation({
		mutationFn: async (updater: (config: GatewayConfig) => GatewayConfig | undefined) => {
			await requireWritableConfigFile(queryClient);
			const current = queryClient.getQueryData<GatewayConfig>(['config']) ?? (await getConfig());
			const next = cloneConfig(current);
			const returned = updater(next);
			const config = returned ?? next;
			await validateGatewayConfig(config);
			await writeConfig(config);
			return config;
		},
		onSuccess: next => {
			queryClient.setQueryData(['config'], next);
			invalidateConfigViews(queryClient);
		}
	});
}

export function useEnableSurface() {
	const queryClient = useQueryClient();
	const update = useUpdateConfig();
	return useMutation({
		mutationFn: async ({
			surface,
			gateway
		}: {
			surface: 'llm' | 'mcp' | 'traffic';
			gateway?: string;
		}) => {
			const runtime = await requireWritableRuntime(queryClient);
			const hybrid = runtime.ui.configStoreMode === 'hybrid';
			function apply(next: GatewayConfig) {
				if (surface === 'llm') {
					next.llm ??= startupLlmConfig(next, gateway);
				} else if (surface === 'mcp') {
					next.mcp ??= startupMcpConfig(next, gateway);
				} else {
					enableTrafficConfig(next);
				}
			}
			if (!hybrid) {
				await update.mutateAsync(next => {
					apply(next);
				});
				return { hybrid };
			}
			const current = await getEffectiveConfig();
			if (surface !== 'traffic' && current[surface]) return { hybrid };
			const next = cloneConfig(current);
			apply(next);
			const gateways = Object.entries(next.gateways ?? {})
				.filter(([name]) => !current.gateways?.[name])
				.map(([name, value]) => ({ ...value, name }));
			if (gateways.length) await putConfigResources('traffic.gateway', gateways);
			if (surface === 'llm') {
				await putConfigResources('llm.settings', [{ gateways: next.llm?.gateways }]);
			} else if (surface === 'mcp') {
				await putConfigResources('mcp.settings', [{ gateways: next.mcp?.gateways }]);
			}
			return { hybrid };
		},
		onSettled: () => invalidateConfigViews(queryClient)
	});
}

export function useUpsertConfigResource() {
	const queryClient = useQueryClient();
	return useMutation({
		mutationFn: async (input: UpsertConfigResourceInput) => {
			await requireWritableRuntime(queryClient);
			if (input.previousId) {
				await updateConfigResource(input.kind, input.previousId, input.value);
				return;
			}
			await putConfigResources(input.kind, [input.value]);
		},
		onSuccess: () => invalidateConfigViews(queryClient)
	});
}

type UpsertConfigResourceInput = {
	[K in ConfigResourceKind]: {
		kind: K;
		value: ConfigResourceValue<K>;
		previousId?: string;
	};
}[ConfigResourceKind];

export function useDeleteConfigResource() {
	const queryClient = useQueryClient();
	return useMutation({
		mutationFn: async (input: { kind: ConfigResourceKind; id: string }) => {
			await requireWritableRuntime(queryClient);
			return deleteConfigResource(input.kind, input.id);
		},
		onSuccess: () => invalidateConfigViews(queryClient)
	});
}

export function useUpsertPolicyResource() {
	const queryClient = useQueryClient();
	return useMutation({
		mutationFn: async (input: { kind: PolicyResourceKind; id: string; value: unknown }) => {
			await requireWritableRuntime(queryClient);
			return updateConfigResource(input.kind, input.id, input.value);
		},
		onSuccess: () => invalidateConfigViews(queryClient)
	});
}

export function useStoredStringState(key: string, defaultValue: string) {
	const [value, setValue] = useState(() => localStorage.getItem(key) ?? defaultValue);
	useEffect(() => {
		localStorage.setItem(key, value);
	}, [key, value]);
	return [value, setValue] as const;
}
