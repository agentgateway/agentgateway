import type { ConfigResourceKind } from '@/api/configResourcesApi';
import { llmSettingsFields, mcpSettingsFields } from '@/config';
import { mcpResourceId, splitMcpResourceId } from '@/mcp';
import type { GatewayConfig } from '@/types';

type Row = Record<string, unknown>;
type Resource = { kind: ConfigResourceKind; id: string; value: unknown; source: 'file' };
const lists = {
	'llm.model': ['llm', 'models'],
	'llm.provider': ['llm', 'providers'],
	'llm.virtualModel': ['llm', 'virtualModels'],
	'identity.apiKey': ['apiKeys'],
	'llm.apiKey': ['llm', 'policies', 'apiKey', 'keys'],

	'traffic.route': ['routes'],
	'traffic.tcpRoute': ['tcpRoutes']
} satisfies Partial<Record<ConfigResourceKind, string[]>>;
const maps = {
	'traffic.gateway': ['gateways'],
	'llm.policy': ['llm', 'policies'],
	'frontend.policy': ['frontendPolicies'],
	'ui.policy': ['ui', 'policies']
} satisfies Partial<Record<ConfigResourceKind, string[]>>;

function section(root: Row, path: string[], create = false): Row {
	for (const key of path) {
		if (create) root[key] ??= {};
		root = (root[key] ?? {}) as Row;
	}
	return root;
}

function identity(kind: string, row: Row, index: number) {
	if (kind === 'llm.apiKey' || kind === 'identity.apiKey')
		return String((row.metadata as Row)?.['agentgateway.dev/id'] ?? `@index:${index}`);
	return String((kind === 'llm.model' ? row.id : undefined) ?? row.name);
}

export function demoResources(config: GatewayConfig, filter?: string) {
	const resources: Resource[] = [];
	function add(kind: ConfigResourceKind, id: string, value: unknown) {
		if (!filter || kind === filter) resources.push({ kind, id, value, source: 'file' });
	}
	for (const kind of Object.keys(lists) as (keyof typeof lists)[]) {
		const path = lists[kind];
		const items = section(config, path.slice(0, -1))[path[path.length - 1]] as Row[] | undefined;
		items?.forEach((row, i) => {
			add(kind, identity(kind, row, i), row);
		});
	}
	for (const kind of Object.keys(maps) as (keyof typeof maps)[]) {
		for (const [id, value] of Object.entries(section(config, maps[kind]))) {
			if (kind === 'llm.policy' && id === 'apiKey') {
				const { keys: _, ...policy } = value as Row;
				add(kind, id, policy);
			} else add(kind, id, value);
		}
	}
	function settings(
		kind: 'llm.settings' | 'mcp.settings',
		group: Row,
		fields: readonly string[],
		endpoint?: string
	) {
		const value = Object.fromEntries(
			fields.filter(key => key in group).map(key => [key, group[key]])
		);
		if (Object.keys(value).length) add(kind, endpoint ?? 'default', { ...value, endpoint });
	}
	if (config.llm) settings('llm.settings', config.llm as Row, llmSettingsFields);
	if (config.mcp)
		for (const group of [config.mcp, ...(config.mcp.endpoints ?? [])]) {
			const endpoint = 'path' in group ? group.path : undefined;
			settings(
				'mcp.settings',
				group as Row,
				endpoint ? mcpSettingsFields.slice(2) : mcpSettingsFields,
				endpoint
			);
			for (const target of group.targets ?? [])
				add('mcp.target', mcpResourceId(target.name, endpoint), { ...target, endpoint });
			for (const [key, value] of Object.entries(group.policies ?? {}))
				add('mcp.policy', mcpResourceId(key, endpoint), value);
		}
	const custom = config.config?.modelCatalog?.find(source => 'inline' in source);
	if (custom) add('modelCatalog', 'default', custom);
	return resources;
}

// Apply resource edits to the same in-memory document returned by the YAML editor.
export function editDemoResource(
	config: GatewayConfig,
	kind: string,
	id: string | undefined,
	input?: Row
) {
	const value = input ? { ...input } : undefined;
	function editList(parent: Row, key: string, previous = id) {
		parent[key] ??= [];
		const rows = parent[key] as Row[];
		const lookup = previous ?? (value && identity(kind, value, rows.length));
		const i = rows.findIndex((row, index) => identity(kind, row, index) === lookup);
		if (!value) {
			if (i >= 0) rows.splice(i, 1);
			return;
		}
		if (kind === 'llm.apiKey' || kind === 'identity.apiKey') {
			value.metadata = {
				...(value.metadata as Row),
				'agentgateway.dev/id': previous ?? crypto.randomUUID()
			};
		}
		if (i < 0) rows.push(value);
		else rows[i] = value;
	}
	function editMap(map: Row, key?: string) {
		if (!key) throw Error('Missing resource name');
		if (value)
			Object.defineProperty(map, key, {
				value,
				enumerable: true,
				writable: true,
				configurable: true
			});
		else delete map[key];
	}
	if (Object.hasOwn(lists, kind)) {
		const path = lists[kind as keyof typeof lists];
		return editList(section(config, path.slice(0, -1), true), path[path.length - 1]);
	}
	if (Object.hasOwn(maps, kind)) {
		const map = section(config, maps[kind as keyof typeof maps], true);
		if (kind === 'traffic.gateway' && value) {
			const name = String(value.name);
			delete value.name;
			if (id && id !== name) delete map[id];
			return editMap(map, name);
		}
		if (kind === 'llm.policy' && id === 'apiKey' && value)
			value.keys = (map.apiKey as Row)?.keys ?? [];
		return editMap(map, id);
	}
	if (kind === 'modelCatalog') {
		const cfg = section(config, ['config'], true);
		const sources = ((cfg.modelCatalog ?? []) as Row[]).filter(s => !('inline' in s));
		if (value?.custom) sources.push({ inline: value.custom });
		cfg.modelCatalog = sources;
		return;
	}
	if (!['mcp.target', 'mcp.settings', 'mcp.policy', 'llm.settings'].includes(kind))
		throw Error('Unsupported resource');
	const previous = id ? splitMcpResourceId(id) : undefined;
	const endpoint = String(
		value?.endpoint ??
			(kind === 'mcp.settings' && id?.startsWith('/') ? id : previous?.endpoint) ??
			''
	);
	if (value) delete value.endpoint;
	let group = section(config, [kind.split('.')[0]], true);
	if (endpoint) {
		group.endpoints ??= [];
		const endpoints = group.endpoints as Row[];
		let match = endpoints.find(item => item.path === endpoint);
		if (!match) {
			match = { path: endpoint };
			endpoints.push(match);
		}
		group = match;
	}
	if (kind === 'mcp.target') return editList(group, 'targets', previous?.name);
	if (kind === 'mcp.policy') return editMap(section(group, ['policies'], true), previous?.name);
	const fields =
		kind === 'llm.settings'
			? llmSettingsFields
			: endpoint
				? mcpSettingsFields.slice(2)
				: mcpSettingsFields;
	for (const field of fields) {
		if (value?.[field] === undefined) delete group[field];
		else group[field] = value[field];
	}
}
