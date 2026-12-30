import { type QueryClient, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { App } from 'antd';
import { useEffect, useMemo, useState } from 'react';

import { ApiError } from '@/api/base';
import { getBudgetStatus } from '@/api/budgetsApi';
import { getConfig, getRawConfig, writeConfig, writeRawConfig } from '@/api/configApi';
import { getConfigDump } from '@/api/configDumpApi';
import {
	type ConfigResource,
	type ConfigResourceKind,
	type ConfigResourceValue,
	deleteConfigResource,
	listConfigResources,
	listConfigResourcesByKind,
	type PolicyResourceKind,
	putConfigResources,
	settingsBySource,
	updateConfigResource
} from '@/api/configResourcesApi';
import { getRuntimeInfo, type RuntimeInfo } from '@/api/runtimeApi';
import { cloneConfig, enableTrafficConfig, startupLlmConfig, startupMcpConfig } from '@/config';
import { validateGatewayConfig } from '@/configValidation';
import {
	apiKeyRef,
	blocksAnonymous,
	featureGatewayListeners,
	hasKeyValue,
	keyLabel,
	requiresMoreThanApiKey
} from '@/credentialDisplay';
import { type McpServerEndpoint, mcpResourceId, mcpTargetEndpoints } from '@/mcp';
import { trafficGatewayMap } from '@/traffic';
import type { CorsPolicy, GatewayConfig, LlmModel } from '@/types';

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

/** Set when the gateway has no loaded local configuration. */
export function runtimeConfigError(runtime: RuntimeInfo | undefined) {
	if (!runtime || runtime.config) return null;
	return new Error(
		runtime.configReload?.lastError ?? 'The gateway configuration could not be read.'
	);
}

export function useRuntimeInfo() {
	return useQuery({
		queryKey: ['runtime'],
		queryFn: getRuntimeInfo,
		// Keep runtime banners such as JWKS recovery current without a reload.
		refetchInterval: 15_000,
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

export function useLlmClientAuth(options?: { enabled?: boolean }) {
	const policyQuery = useConfigResourcesByKind('llm.policy', options);
	const settingsQuery = useConfigResourcesByKind('llm.settings', options);
	const gateways = useConfigResourcesByKind('traffic.gateway', options);
	const policies = policyQuery.data?.resources;
	const local = policies?.find(row => row.id === 'apiKey')?.value;
	const required = policies?.find(row => row.id === 'requireAuthentication')?.value;
	const listeners =
		settingsQuery.isSuccess && gateways.isSuccess
			? featureGatewayListeners(
					settingsBySource(settingsQuery.data.resources).merged,
					gateways.data.resources
				)
			: [];
	const gatewayPolicy = listeners.length > 0 && listeners.every(item => item?.apiKey);
	function strictPolicy(key: 'apiKey' | 'jwtAuth' | 'basicAuth') {
		return (
			blocksAnonymous(key, policies?.find(row => row.id === key)?.value) ||
			(listeners.length > 0 && listeners.every(item => blocksAnonymous(key, item?.[key])))
		);
	}
	const requiresBasicAuth =
		strictPolicy('basicAuth') ||
		(Array.isArray(required) && required.length === 1 && required[0] === 'basicAuth');
	const requiresCredential = requiresBasicAuth || strictPolicy('apiKey') || strictPolicy('jwtAuth');
	const requiresOidc = blocksAnonymous('oidc', policies?.find(row => row.id === 'oidc')?.value);
	const acceptsKeys = Boolean(
		policyQuery.isSuccess &&
			!requiresBasicAuth &&
			!strictPolicy('jwtAuth') &&
			!requiresOidc &&
			!listeners.some(requiresMoreThanApiKey) &&
			(!Array.isArray(required) || !required.length || required.includes('apiKey')) &&
			(local || gatewayPolicy)
	);
	return {
		queries: [policyQuery, settingsQuery, gateways],
		readyForTest:
			policyQuery.isSuccess && settingsQuery.isSuccess && gateways.isSuccess && !requiresOidc,
		local,
		acceptsKeys,
		acceptsSession: !requiresCredential && Array.isArray(required) && required.includes('oidc'),
		requiresCredential: requiresCredential || (Array.isArray(required) && required.length > 0),
		requiresBasicAuth,
		policiesHidden: policyQuery.forbidden
	};
}

/**
 * What a client needs to send requests to the LLM gateway. A hidden kind is left empty;
 * `modelsHidden` tells no visible models apart from no models.
 */
export function useLlmClientData(options?: { enabled?: boolean; loadKeys?: boolean }) {
	const modelQuery = useConfigResourcesByKind('llm.model', options);
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel', options);
	const providerQuery = useConfigResourcesByKind('llm.provider', options);
	const loadKeys = options?.enabled !== false && options?.loadKeys !== false;
	const apiKeyQuery = useConfigResourcesByKind('llm.apiKey', { enabled: loadKeys });
	const {
		queries: authQueries,
		local,
		acceptsKeys,
		acceptsSession,
		requiresCredential,
		requiresBasicAuth,
		policiesHidden
	} = useLlmClientAuth(options);
	const globalApiKeyQuery = useConfigResourcesByKind('identity.apiKey', {
		enabled: loadKeys && acceptsKeys
	});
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
	const apiKeys = useMemo(() => {
		if (!loadKeys || !acceptsKeys) return [];
		const rows = [
			...(local ? (apiKeyQuery.data?.resources ?? []) : []),
			...(globalApiKeyQuery.data?.resources ?? [])
		];
		return rows.flatMap(row =>
			hasKeyValue(row.value)
				? [
						{
							ref: apiKeyRef(row),
							key: row.value.key,
							label: keyLabel(row.value),
							kind: row.kind
						}
					]
				: []
		);
	}, [loadKeys, acceptsKeys, local, apiKeyQuery.data, globalApiKeyQuery.data]);
	const queries = [
		modelQuery,
		virtualModelQuery,
		providerQuery,
		...(loadKeys ? [apiKeyQuery] : []),
		...authQueries,
		...(loadKeys && acceptsKeys ? [globalApiKeyQuery] : [])
	];
	return {
		models,
		virtualModels,
		providers,
		apiKeys,
		acceptsKeys,
		acceptsSession,
		requiresCredential,
		requiresBasicAuth,
		policiesHidden,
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
	return {
		endpoints,
		targetsHidden: targetQuery.forbidden,
		targetsLoaded: targetQuery.isSuccess,
		targetsError: targetQuery.error,
		corsFor
	};
}

export function useMcpClientAuth(endpoint: McpServerEndpoint | undefined) {
	const policies = useConfigResourcesByKind('mcp.policy');
	const settings = useConfigResourcesByKind('mcp.settings');
	const gateways = useConfigResourcesByKind('traffic.gateway');
	const listeners =
		settings.data && gateways.data
			? featureGatewayListeners(
					settingsBySource(settings.data.resources).merged,
					gateways.data.resources
				)
			: [];
	function policy(key: string) {
		const rows = policies.data?.resources;
		return (
			rows?.find(row => row.id === mcpResourceId(key, endpoint?.path)) ??
			rows?.find(row => row.id === key)
		)?.value;
	}
	const required = policy('requireAuthentication');
	const strict = (key: 'apiKey' | 'basicAuth' | 'jwtAuth') =>
		blocksAnonymous(key, policy(key)) ||
		(listeners.length > 0 && listeners.every(listener => blocksAnonymous(key, listener?.[key])));
	const requiresToken =
		blocksAnonymous('mcpAuthentication', policy('mcpAuthentication')) ||
		strict('jwtAuth') ||
		strict('basicAuth');
	const acceptsSession =
		Array.isArray(required) && required.includes('oidc') && !requiresToken && !strict('apiKey');
	const acceptsKeys =
		policies.isSuccess &&
		!requiresToken &&
		!blocksAnonymous('oidc', policy('oidc')) &&
		!listeners.some(requiresMoreThanApiKey) &&
		(!Array.isArray(required) || !required.length || required.includes('apiKey')) &&
		Boolean(
			policy('apiKey') || (listeners.length && listeners.every(listener => listener?.apiKey))
		);
	return {
		acceptsSession,
		acceptsKeys,
		/** Clients discover OAuth sign-in from the endpoint itself. */
		negotiatesAuth: Boolean(policy('mcpAuthentication')),
		requiresBearer: strict('jwtAuth') || blocksAnonymous('oidc', policy('oidc')),
		policiesKnown: policies.isSuccess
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

const savedMessage = { key: 'config-saved', content: 'Configuration saved' };

function invalidateConfigViews(queryClient: ReturnType<typeof useQueryClient>) {
	void queryClient.invalidateQueries({ queryKey: ['configResources'] });
	void queryClient.invalidateQueries({ queryKey: ['config'] });
	void queryClient.invalidateQueries({ queryKey: ['rawConfigText'] });
	void queryClient.invalidateQueries({ queryKey: ['config_dump'] });
	void queryClient.invalidateQueries({ queryKey: ['config_dump_mode'] });
	return queryClient.invalidateQueries({ queryKey: ['runtime'] });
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
			return invalidateConfigViews(queryClient);
		}
	});
}

export function useUpdateConfig() {
	const queryClient = useQueryClient();
	const { message } = App.useApp();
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
			void message.success(savedMessage);
			queryClient.setQueryData(['config'], next);
			return invalidateConfigViews(queryClient);
		}
	});
}

export function useCreateModels() {
	const queryClient = useQueryClient();
	return useMutation({
		mutationFn: async (models: LlmModel[]) => {
			await requireWritableRuntime(queryClient);
			return putConfigResources('llm.model', models, true);
		},
		onSuccess: () => invalidateConfigViews(queryClient)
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
			if (surface !== 'traffic' && runtime.config?.[surface]) return { hybrid };
			const list = <K extends ConfigResourceKind>(kind: K) =>
				queryClient.fetchQuery({
					queryKey: ['configResources', kind],
					queryFn: () => listConfigResourcesByKind(kind)
				});
			const [file, gatewayList, llmSettings, mcpSettings] = await Promise.all([
				queryClient.fetchQuery({ queryKey: ['config'], queryFn: getConfig }),
				list('traffic.gateway'),
				list('llm.settings'),
				list('mcp.settings')
			]);
			// The file config with the gateways and the shared LLM and MCP settings from both the file
			// and the database: a new gateway must not take a port they use.
			const current = cloneConfig(file);
			if (gatewayList.resources.length) current.gateways = trafficGatewayMap(gatewayList.resources);
			const shared = (resources: { id: string; value: object }[]) =>
				Object.assign(
					{},
					...resources.filter(resource => resource.id === 'default').map(r => r.value)
				);
			if (runtime.config?.llm) current.llm = { ...shared(llmSettings.resources), ...current.llm };
			if (runtime.config?.mcp) current.mcp = { ...shared(mcpSettings.resources), ...current.mcp };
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

/**
 * The row of `kind/id` as it was when its editor or dialog opened, to pass as a write's `row`.
 * Pass no `id` while closed. Not for an editor that stays open after saving: its row goes stale.
 */
export function useLoadedRow<R extends ConfigResource[]>(
	resources: R | undefined,
	kind: ConfigResourceKind,
	id: string | undefined
) {
	const [loaded, setLoaded] = useState<R[number]>();
	const current = id
		? (resources?.find(row => row.kind === kind && row.id === id) as R[number] | undefined)
		: undefined;
	// Reads the list once per open, or once it loads, and then ignores its refetches.
	if (loaded?.kind !== kind || loaded?.id !== id) {
		if (loaded !== current) setLoaded(current);
		return current;
	}
	return loaded;
}

/**
 * The revision an item write sends as `If-Match`: that of the row the editor loaded, so a change
 * made since then fails; else that of the lists on screen.
 */
function loadedRevision(
	queryClient: QueryClient,
	kind: ConfigResourceKind,
	id: string,
	row: ConfigResource | undefined
) {
	if (row) return row.revision;
	return queryClient
		.getQueriesData<{ resources: ConfigResource[] }>({
			queryKey: ['configResources'],
			type: 'active'
		})
		.flatMap(([, data]) => data?.resources ?? [])
		.find(row => row.kind === kind && row.id === id)?.revision;
}

/** Runs an item write, refreshing the config views and explaining the failure when its revision is stale. */
async function withStaleWriteRefresh<T>(
	queryClient: QueryClient,
	write: () => Promise<T>
): Promise<T> {
	try {
		return await write();
	} catch (err) {
		if (!(err instanceof ApiError && err.status === 412)) throw err;
		void invalidateConfigViews(queryClient);
		throw new Error(
			'This resource changed after you opened it. Reopen it to load the latest version, then reapply your changes.'
		);
	}
}

// Saved without a previous ID even when they exist; other kinds are created that way.
const singletonKinds = new Set<ConfigResourceKind>([
	'modelCatalog',
	'llm.settings',
	'mcp.settings',
	'ui.settings'
]);

export function useUpsertConfigResource() {
	const queryClient = useQueryClient();
	const { message } = App.useApp();
	return useMutation({
		mutationFn: async (input: UpsertConfigResourceInput) => {
			await requireWritableRuntime(queryClient);
			const previousId = input.previousId;
			if (previousId) {
				const revision = loadedRevision(queryClient, input.kind, previousId, input.row);
				return withStaleWriteRefresh(queryClient, () =>
					updateConfigResource(input.kind, previousId, input.value, revision)
				);
			}
			return putConfigResources(input.kind, [input.value], !singletonKinds.has(input.kind));
		},
		onSuccess: () => {
			void message.success(savedMessage);
			return invalidateConfigViews(queryClient);
		}
	});
}

type UpsertConfigResourceInput = {
	[K in ConfigResourceKind]: {
		kind: K;
		value: ConfigResourceValue<K>;
		previousId?: string;
		/** The row of `previousId` as the editor loaded it. */
		row?: ConfigResource;
	};
}[ConfigResourceKind];

export function useDeleteConfigResource() {
	const queryClient = useQueryClient();
	const { message } = App.useApp();
	return useMutation({
		mutationFn: async (input: { kind: ConfigResourceKind; id: string; row?: ConfigResource }) => {
			await requireWritableRuntime(queryClient);
			const revision = loadedRevision(queryClient, input.kind, input.id, input.row);
			return withStaleWriteRefresh(queryClient, () =>
				deleteConfigResource(input.kind, input.id, revision)
			);
		},
		onSuccess: () => {
			void message.success(savedMessage);
			return invalidateConfigViews(queryClient);
		}
	});
}

export function useUpsertPolicyResource() {
	const queryClient = useQueryClient();
	const { message } = App.useApp();
	return useMutation({
		mutationFn: async (input: {
			kind: PolicyResourceKind;
			id: string;
			value: unknown;
			row?: ConfigResource;
		}) => {
			await requireWritableRuntime(queryClient);
			const revision = loadedRevision(queryClient, input.kind, input.id, input.row);
			return withStaleWriteRefresh(queryClient, () =>
				updateConfigResource(input.kind, input.id, input.value, revision)
			);
		},
		onSuccess: () => {
			void message.success(savedMessage);
			return invalidateConfigViews(queryClient);
		}
	});
}

export function useStoredStringState(key: string, defaultValue: string) {
	const [value, setValue] = useState(() => localStorage.getItem(key) ?? defaultValue);
	useEffect(() => {
		localStorage.setItem(key, value);
	}, [key, value]);
	return [value, setValue] as const;
}
