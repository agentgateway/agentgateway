import { dump, load } from 'js-yaml';

import type { RuntimeInfo } from '@/api/runtimeApi';
import { demoActivity } from '@/demo/activity';
import { demoConfig } from '@/demo/data';
import { demoResources, editDemoResource } from '@/demo/resources';
import type { GatewayConfig } from '@/types';

let config: GatewayConfig = structuredClone(import.meta.env.PR_DEMO_CONFIG ?? demoConfig);
let rawConfig: string | undefined;

const startedAt = Date.now();
const catalog = [
	{ provider: 'openai', models: ['gpt-4o-mini', 'text-embedding-3-small'] },
	{ provider: 'anthropic', models: ['claude-haiku-4-5'] }
];

function budgetStatus() {
	const observedAt = Date.now();
	const budgets = (config.llm?.policies?.apiKey?.keys ?? []).flatMap(key =>
		(key.budgets ?? []).map(budget => {
			const limit = Number(budget.limit.amount);
			const used = budget.name === 'monthly-support' ? 12.45 : 0;
			const durationMs = budget.window ? 30 * 86400000 : null;
			return {
				apiKeyName: key.metadata?.name,
				name: budget.name,
				limit: { unit: budget.limit.unit, amount: String(limit) },
				usage: {
					used: String(used),
					remaining: String(Math.max(limit - used, 0).toFixed(2)),
					exceeded: used >= limit
				},
				window: {
					start: startedAt,
					end: durationMs ? startedAt + durationMs : null,
					durationMs,
					expired: false
				},
				onBudgetExceeded: budget.onBudgetExceeded,
				updatedAt: observedAt
			};
		})
	);
	return { observedAt, budgets };
}

export function requestDemoApi(path: string, init?: RequestInit): Response {
	const endpoint = path.split('?')[0];
	const method = init?.method ?? 'GET';

	if (method === 'GET') {
		switch (endpoint) {
			case '/api/runtime': {
				const runtime: RuntimeInfo = {
					build: {
						version: 'demo',
						gitRevision: 'demo',
						rustVersion: '',
						buildProfile: 'demo',
						buildTarget: 'browser'
					},
					ui: {
						gatewayMode: 'standalone',
						configStoreMode: 'file'
					},
					config: {
						llm: Boolean(config.llm),
						mcp: Boolean(config.mcp),
						ui: Boolean(config.ui),
						traffic: Boolean(config.binds?.length || config.gateways),
						binds: Boolean(config.binds?.length),
						database: Boolean(config.config?.database),
						endpoints: {
							llm: config.llm
								? { kind: 'listener', scheme: 'http', port: config.llm.port ?? 4000 }
								: undefined,
							mcp: config.mcp
								? { kind: 'listener', scheme: 'http', port: config.mcp.port ?? 3000 }
								: undefined
						}
					},
					configReload: { synchronized: true, lastError: null }
				};
				return Response.json(runtime);
			}
			case '/api/budgets/status':
				return Response.json(budgetStatus());
			case '/api/costs/catalog':
				return Response.json({
					providers: Object.fromEntries(
						catalog.map(({ provider, models }) => [
							provider,
							{ models: Object.fromEntries(models.map(model => [model, {}])) }
						])
					)
				});
			case '/api/costs/models':
				return Response.json({ loaded: true, providers: catalog });
			case '/api/config':
				return Response.json(config);
			case '/api/config/raw':
				return new Response(rawConfig ?? dump(config, { noRefs: true }));
		}
	}
	const body = typeof init?.body === 'string' ? init.body : '';
	if (endpoint === '/api/config/resources' || endpoint.startsWith('/api/config/resources/')) {
		const [, , , , kind, id] = endpoint.split('/').map(decodeURIComponent);
		if (method === 'GET') return Response.json({ resources: demoResources(config, kind) });
		if (kind && (method === 'PUT' || (method === 'DELETE' && id))) {
			try {
				const next = structuredClone(config);
				if (method === 'DELETE') editDemoResource(next, kind, id);
				else {
					const data = JSON.parse(body);
					for (const item of data.resources ?? [data]) {
						if (item.value === undefined) throw Error('Missing resource value');
						editDemoResource(next, kind, id, item.value);
					}
				}
				config = next;
				rawConfig = undefined;
				return Response.json({ status: 'ok', resources: demoResources(config, kind) });
			} catch (error) {
				return new Response(String(error), { status: 400 });
			}
		}
	}
	if (method === 'POST') {
		if (endpoint.startsWith('/api/logs/')) {
			const response = demoActivity(endpoint, body);
			if (response) return response;
		}
		if (endpoint === '/api/costs/refresh-base')
			return Response.json({
				providers: catalog.length,
				models: catalog.flatMap(p => p.models).length
			});
	}

	if (method === 'POST' && (endpoint === '/api/config' || endpoint === '/api/config/raw')) {
		const isYaml = endpoint === '/api/config/raw';
		try {
			const next = isYaml ? load(body) : JSON.parse(body);
			if (!next || typeof next !== 'object' || Array.isArray(next)) {
				return new Response('Expected a configuration object', { status: 400 });
			}
			config = next;
			rawConfig = isYaml ? body : undefined;
			return Response.json({ status: 'ok', message: 'saved' });
		} catch {
			return new Response('Invalid configuration', { status: 400 });
		}
	}

	return new Response(`Demo endpoint unavailable: ${method} ${endpoint}`, { status: 501 });
}

export function demoChat(model: string) {
	const route = config.llm?.models?.find(item => item.name === model);
	const target = route?.params?.model ?? model;
	const content = `Offline demo · ${target}\n\nThe support queue has three open tickets. Two are billing questions and one is a feature request. This is a sample response, generated locally without contacting a provider.`;
	return {
		id: 'demo-completion',
		model,
		choices: [{ index: 0, message: { role: 'assistant', content }, finish_reason: 'stop' }]
	};
}

export function demoMcp(body: unknown) {
	const { id, method, params } = body as { id: number; method: string; params?: { name?: string } };
	const tools = (config.mcp?.targets ?? []).map(target => ({
		name: `${target.name}_search`,
		description: `Search sample records from ${target.name}`,
		inputSchema: {
			type: 'object',
			properties: { query: { type: 'string', description: 'Search terms' } }
		}
	}));
	let result: unknown;
	switch (method) {
		case 'initialize':
			result = {
				protocolVersion: '2025-03-26',
				capabilities: { tools: {} },
				serverInfo: { name: 'demo', version: '1' }
			};
			break;
		case 'tools/list':
			result = { tools };
			break;
		case 'tools/call':
			result = {
				content: [
					{
						type: 'text',
						text:
							params?.name === 'tickets_search'
								? 'Demo ticket 42 · Billing question · Awaiting review'
								: 'Demo handbook · Unopened items can be returned within 30 days.'
					}
				]
			};
			break;
		default:
			result = {};
	}
	return { sessionId: 'demo', body: { id, jsonrpc: '2.0', result } as unknown, status: 200 };
}
