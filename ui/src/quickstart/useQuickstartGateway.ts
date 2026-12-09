import { useQueryClient } from '@tanstack/react-query';

import type { ConfigResource, ConfigResourceKind } from '@/api/configResourcesApi';
import { getRuntimeInfo } from '@/api/runtimeApi';
import { corsNeedsUpdate, playgroundCorsPolicy, waitForLlmCors } from '@/cors';
import { isMockBackend } from '@/embed/embedMode';
import { llmPlaygroundEndpoint, mcpPlaygroundEndpoint } from '@/gatewayUrls';
import {
	runtimeConfigError,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useEnableSurface,
	useRuntimeInfo,
	useUpsertConfigResource,
	useUpsertPolicyResource
} from '@/hooks';
import {
	demoKeyName,
	mockModelName,
	mockPort,
	type PresetId,
	presets,
	presetValue,
	providerModelName,
	snapshotValue
} from '@/quickstart/flows';
import { canonicalJson, isEdited, type QuickstartState } from '@/quickstart/state';
import { updateQuickstart } from '@/quickstart/store';
import type { CorsPolicy } from '@/types';

export type RowStatus = 'missing' | 'created' | 'edited' | 'exists' | 'unavailable';

const kinds = [
	'traffic.gateway',
	'traffic.route',
	'llm.model',
	'llm.policy',
	'llm.apiKey',
	'mcp.target',
	'mcp.policy'
] as const satisfies ConfigResourceKind[];

/** Live gateway state for the quickstart: what each preset row shows, and how to write it. */
export function useQuickstartGateway(state: QuickstartState) {
	const runtime = useRuntimeInfo();
	const mode = useConfigDumpMode();
	const dumpMode = mode.data?.mode === 'dump';
	const enabled = Boolean(mode.data) && !dumpMode;
	const queries = {
		'traffic.gateway': useConfigResourcesByKind('traffic.gateway', { enabled }),
		'traffic.route': useConfigResourcesByKind('traffic.route', { enabled }),
		'llm.model': useConfigResourcesByKind('llm.model', { enabled }),
		'llm.policy': useConfigResourcesByKind('llm.policy', { enabled }),
		'llm.apiKey': useConfigResourcesByKind('llm.apiKey', { enabled }),
		'mcp.target': useConfigResourcesByKind('mcp.target', { enabled }),
		'mcp.policy': useConfigResourcesByKind('mcp.policy', { enabled })
	};
	const queryClient = useQueryClient();
	const enable = useEnableSurface();
	const upsert = useUpsertConfigResource();
	const upsertPolicy = useUpsertPolicyResource();
	const remove = useDeleteConfigResource();

	const readOnly = dumpMode || runtime.data?.ui.configStoreMode === 'readOnly';
	const loading = mode.isLoading || runtime.isLoading || kinds.some(k => queries[k].isLoading);
	const error =
		runtime.error ??
		kinds.map(k => queries[k].error).find(Boolean) ??
		runtimeConfigError(runtime.data) ??
		null;
	const endpoints = runtime.data?.config?.endpoints;
	const llmEndpoint = llmPlaygroundEndpoint(endpoints?.llm);
	const mcpEndpoint = mcpPlaygroundEndpoint(endpoints?.mcp);

	const resources = {} as Record<(typeof kinds)[number], ConfigResource[]>;
	for (const k of kinds) resources[k] = (queries[k].data?.resources ?? []) as ConfigResource[];

	function live(id: PresetId) {
		const preset = presets[id];
		const list = resources[preset.kind as (typeof kinds)[number]] ?? [];
		if (preset.kind === 'llm.apiKey') {
			return list.find(r => keyName(r.value) === demoKeyName);
		}
		if (preset.policy) return list.find(r => r.id === preset.name);
		const found = list.find(r => r.id === preset.name || valueName(r.value) === preset.name);
		// Gateways are keyed by name, so their value leaves it out.
		if (found && preset.kind === 'traffic.gateway') {
			return { ...found, value: { name: found.id, ...(found.value as object) } } as ConfigResource;
		}
		return found;
	}

	// A gateway port nobody else uses, from 4100 up.
	const freePort = (() => {
		const own = live('mockGateway');
		const ownPort = (own?.value as { port?: number } | undefined)?.port;
		if (ownPort) return ownPort;
		const used = new Set(
			resources['traffic.gateway'].map(r => (r.value as { port?: number }).port)
		);
		for (const endpoint of [endpoints?.llm, endpoints?.mcp]) {
			if (endpoint?.kind === 'listener') used.add(endpoint.port);
		}
		let port = mockPort;
		while (used.has(port)) port++;
		return port;
	})();

	function corsReady(id: 'llmCors' | 'mcpCors') {
		const target = id === 'llmCors' ? 'llm' : 'mcp';
		if ((target === 'llm' ? llmEndpoint : mcpEndpoint).sameOrigin) return true;
		const policy = live(id)?.value as CorsPolicy | undefined;
		return Boolean(policy) && !corsNeedsUpdate(policy, target);
	}

	function status(id: PresetId): RowStatus {
		if (readOnly) return 'unavailable';
		const created = state.resources[id];
		if (id === 'llmCors' || id === 'mcpCors') {
			if (!corsReady(id)) return 'missing';
			return created ? 'created' : 'exists';
		}
		const resource = live(id);
		if (!resource) return 'missing';
		if (!created) return 'exists';
		return isEdited(resource.value, created.snapshot) ? 'edited' : 'created';
	}

	function value(id: PresetId) {
		const existing =
			id === 'llmCors' || id === 'mcpCors'
				? playgroundCorsPolicy(
						live(id)?.value as CorsPolicy | undefined,
						id === 'llmCors' ? 'llm' : 'mcp'
					)
				: live(id)?.value;
		return presetValue(id, { state, providerKey: '', mockPort: freePort, existing });
	}

	/** Writes a preset, or an edited draft of it, and records its snapshot. */
	async function write(id: PresetId, options: { draft?: unknown; providerKey?: string } = {}) {
		const preset = presets[id];
		// The surface goes first, so its startup gateway never lands on the mock gateway.
		const surface =
			preset.kind.startsWith('mcp') || (preset.kind.startsWith('traffic') && id === 'toolsRoute')
				? 'mcp'
				: preset.kind.startsWith('traffic') && state.activeFlow === 'mcp'
					? 'mcp'
					: 'llm';
		const fresh = await queryClient.fetchQuery({
			queryKey: ['runtime'],
			queryFn: getRuntimeInfo,
			staleTime: 0
		});
		if (!fresh.config?.[surface]) {
			// Enabling rewrites the whole file, so it must start from the file as it is now.
			queryClient.removeQueries({ queryKey: ['config'], exact: true });
			await enable.mutateAsync({ surface });
		}
		let demoKey = state.demoKey;
		if (id === 'demoKey' && !demoKey) {
			demoKey = `vk-qs-${Array.from(crypto.getRandomValues(new Uint8Array(6)), b => b.toString(16).padStart(2, '0')).join('')}`;
			updateQuickstart(current => ({ ...current, demoKey }));
		}
		const base = presetValue(id, {
			state: { ...state, demoKey },
			providerKey: options.providerKey ?? '',
			mockPort: freePort,
			existing:
				id === 'llmCors' || id === 'mcpCors'
					? playgroundCorsPolicy(
							live(id)?.value as CorsPolicy | undefined,
							id === 'llmCors' ? 'llm' : 'mcp'
						)
					: live(id)?.value
		});
		let written = options.draft ?? base;
		if (id === 'demoKey') written = { ...(written as object), key: demoKey };
		if (id === 'providerModel' && options.draft) {
			// A draft never holds the provider key; it is added back on write.
			const draft = written as { params?: Record<string, unknown> };
			written = {
				...draft,
				params: { ...draft.params, apiKey: (base as typeof draft).params?.apiKey }
			};
		}
		const hadCors = (id === 'llmCors' || id === 'mcpCors') && Boolean(live(id));
		const existing = live(id);
		if (preset.policy) {
			await upsertPolicy.mutateAsync({
				kind: preset.kind as 'llm.policy',
				id: preset.name,
				value: written
			});
		} else {
			await upsert.mutateAsync({
				kind: preset.kind,
				value: written,
				previousId: existing?.id
			} as Parameters<typeof upsert.mutateAsync>[0]);
		}
		updateQuickstart(current => {
			const drafts = { ...current.drafts };
			if (!options.draft) delete drafts[id];
			if (hadCors && !current.resources[id]) return { ...current, drafts };
			return {
				...current,
				drafts,
				resources: {
					...current.resources,
					[id]: {
						kind: preset.kind,
						id: preset.name,
						snapshot: canonicalJson(snapshotValue(id, base)),
						createdAt: current.resources[id]?.createdAt ?? new Date().toISOString()
					}
				}
			};
		});
		if (id === 'llmCors' && !llmEndpoint.sameOrigin) await waitForLlmCors(llmEndpoint.baseUrl);
		// The gateway reloads its file a moment after a write; the admin API has no revision to wait on.
		else if (!isMockBackend()) await new Promise(resolve => setTimeout(resolve, 600));
		void queryClient.invalidateQueries({ queryKey: ['quickstart'] });
	}

	/** Deletes what the quickstart created, newest first. */
	async function removeCreated(ids: PresetId[]) {
		const ordered = ids
			.filter(id => state.resources[id] && live(id))
			.sort((a, b) => state.resources[b].createdAt.localeCompare(state.resources[a].createdAt));
		for (const id of ordered) {
			const resource = live(id);
			if (resource) await remove.mutateAsync({ kind: presets[id].kind, id: resource.id });
		}
		updateQuickstart(current => {
			const next = { ...current.resources };
			for (const id of ordered) delete next[id];
			return { ...current, resources: next };
		});
		return ordered.length;
	}

	// The model the chat panels use: the one created most recently.
	const chatModel = (() => {
		const mock = state.resources.mockModel?.createdAt ?? '';
		const provider = state.resources.providerModel?.createdAt ?? '';
		if (provider > mock && live('providerModel')) return providerModelName;
		if (live('mockModel')) return mockModelName;
		if (live('providerModel')) return providerModelName;
		return state.upstream.llm === 'provider' ? providerModelName : mockModelName;
	})();
	// Another browser has no stored key, but the gateway may keep it raw.
	const liveKey = (live('demoKey')?.value as { key?: unknown } | undefined)?.key;
	const chatKey = live('demoKey')
		? (state.demoKey ?? (typeof liveKey === 'string' ? liveKey : undefined))
		: undefined;
	const strictKeys = (live('apiKeyPolicy')?.value as { mode?: string } | undefined)?.mode;

	return {
		loading,
		error,
		readOnly,
		dumpMode,
		live,
		status,
		value,
		write,
		removeCreated,
		llmEndpoint,
		mcpEndpoint,
		chatModel,
		chatKey,
		apiKeyMode: strictKeys,
		models: resources['llm.model'],
		mcpTargets: resources['mcp.target']
	};
}

export type QuickstartGateway = ReturnType<typeof useQuickstartGateway>;

function keyName(value: unknown) {
	return (value as { metadata?: { name?: unknown } } | undefined)?.metadata?.name;
}

function valueName(value: unknown) {
	return (value as { name?: unknown } | undefined)?.name;
}
