// In-browser gateway for `?mock=true`: admin API, chat and MCP answered from memory.
// Ported from tests/fixtures.ts mockGateway; only type imports so `node --test` can load it.
import { dump, load } from 'js-yaml';

import type { LogEntry } from '@/types';

type Json = Record<string, unknown>;

export type MockState = {
	config: Json;
	rawConfig: string | null;
	logs: LogEntry[];
	buckets: Record<string, { tokens: number; at: number }>;
};

const storageKey = 'agentgateway.quickstart.embed.v1';
const llmSettingsFields = ['gateways', 'port', 'tls'];
const mcpSettingsFields = [
	'gateways',
	'port',
	'statefulMode',
	'prefixMode',
	'failureMode',
	'sseKeepAlive',
	'dnsRebindingProtection',
	'server'
];

export function initialMockState(): MockState {
	return {
		config: { config: { logging: { database: { url: 'sqlite::memory:' } } }, binds: [] },
		rawConfig: null,
		logs: [],
		buckets: {}
	};
}

export function createMockBackend(
	state: MockState = initialMockState(),
	save: (state: MockState) => void = () => {},
	now: () => number = Date.now
) {
	async function handle(url: string, init: RequestInit = {}): Promise<Response> {
		const { pathname } = new URL(url, 'http://mock.invalid');
		const method = (init.method ?? 'GET').toUpperCase();
		const body = typeof init.body === 'string' ? init.body : '';
		const headers = new Headers(init.headers);
		const result = pathname.startsWith('/api/')
			? admin(pathname, method, body)
			: pathname.endsWith('/v1/chat/completions')
				? await chat(parse(body), headers)
				: pathname.endsWith('/v1/models')
					? json({ object: 'list', data: models().map(id => ({ id, object: 'model' })) })
					: method === 'POST'
						? mcp(parse(body), headers)
						: notImplemented(method, pathname);
		if (method !== 'GET') save(state);
		return result;
	}

	function admin(path: string, method: string, body: string): Response {
		const { config } = state;
		if (path === '/api/runtime') return json(runtime(config));
		if (path === '/api/config') {
			if (method === 'GET') return json(config);
			if (method === 'POST') {
				state.config = parse(body);
				state.rawConfig = null;
				return json({ status: 'ok', message: 'saved' });
			}
		}
		if (path === '/api/config/raw') {
			if (method === 'GET') {
				return new Response(state.rawConfig ?? dump(config, { noRefs: true }), {
					headers: { 'Content-Type': 'text/plain' }
				});
			}
			if (method === 'POST') {
				state.rawConfig = body;
				state.config = record(load(body));
				return json({ status: 'ok', message: 'saved' });
			}
		}
		if (path.startsWith('/api/config/resources')) {
			const [kind, id] = path
				.slice('/api/config/resources'.length)
				.split('/')
				.filter(Boolean)
				.map(decodeURIComponent);
			if (method === 'GET') return json({ resources: fileResources(config, kind) });
			if (method === 'PUT' && kind) {
				const input = parse(body) as { value?: unknown; resources?: Array<{ value: unknown }> };
				const values = input.resources?.map(resource => resource.value) ?? [input.value];
				try {
					const resources = values.map(value => upsertResource(config, kind, value, id, now()));
					return json({ resources });
				} catch (err) {
					return text(400, err instanceof Error ? err.message : String(err));
				}
			}
			if (method === 'DELETE' && kind && id) {
				deleteResource(config, kind, id);
				return json({ status: 'ok', message: 'deleted' });
			}
		}
		if (path === '/api/logs/search') return json(searchLogs(state.logs, parse(body)));
		if (path === '/api/logs/get') {
			const id = parse(body).id;
			return json({ log: state.logs.find(log => log.id === id) ?? null });
		}
		if (path === '/api/logs/analytics/summary') {
			return json(analyticsSummary(state.logs, parse(body), now()));
		}
		if (path === '/api/budgets/status') return json(budgetStatus(config, state.logs, now()));
		return notImplemented(method, path);
	}

	function models() {
		return array(record(state.config.llm).models).map(model => stringValue(record(model).name));
	}

	async function chat(request: Json, headers: Headers): Promise<Response> {
		const started = now();
		const llm = record(state.config.llm);
		const policies = record(llm.policies);
		const modelName = stringValue(request.model);
		const model = array(llm.models)
			.map(record)
			.find(item => item.name === modelName || matchesPattern(stringValue(item.name), modelName));
		const messages = array(request.messages).map(record);
		const prompt = stringValue(messages.at(-1)?.content);
		const log = (status: number, error: string | null, reply?: string, keyName?: string) => {
			state.logs.push(
				chatLog({
					started,
					durationMs: 20 + Math.floor(Math.random() * 61),
					status,
					error,
					model: modelName,
					provider: model ? providerName(model.provider) : null,
					prompt,
					reply,
					keyName
				})
			);
		};

		const auth = await checkApiKey(record(policies.apiKey), headers.get('authorization'));
		if (!auth.ok) {
			log(401, auth.message);
			return text(401, auth.message);
		}
		if (!takeRateLimit(state, policies.localRateLimit, now())) {
			log(429, 'rate limit exceeded', undefined, auth.name);
			return text(429, 'rate limit exceeded');
		}
		if (!model) {
			const message = `model ${modelName} not found`;
			log(404, message, undefined, auth.name);
			return text(404, message);
		}
		const guarded = applyGuardrails(record(policies.guardrails), messages);
		if (guarded.rejected) {
			log(guarded.rejected.status, guarded.rejected.body, undefined, auth.name);
			return text(guarded.rejected.status, guarded.rejected.body);
		}
		const content = `Mock reply. You said: ${stringValue(guarded.messages.at(-1)?.content)}`;
		log(200, null, content, auth.name);
		return json({
			id: `chatcmpl-${randomId()}`,
			object: 'chat.completion',
			created: 0,
			model: modelName,
			choices: [{ index: 0, finish_reason: 'stop', message: { role: 'assistant', content } }],
			usage: { prompt_tokens: 12, completion_tokens: 9, total_tokens: 21 }
		});
	}

	function mcp(request: Json, headers: Headers): Response {
		const sessionHeaders = { 'mcp-session-id': headers.get('mcp-session-id') ?? 'mock-session' };
		const reply = (result: unknown) =>
			json({ jsonrpc: '2.0', id: request.id ?? null, ...record(result) }, sessionHeaders);
		const mcpConfig = record(state.config.mcp);
		if (!array(mcpConfig.targets).length) {
			return text(404, 'No MCP targets are configured.');
		}
		const rules = mcpRules(record(mcpConfig.policies).mcpAuthorization);
		const visible = demoTools.filter(tool => toolAllowed(rules, tool.name));
		switch (request.method) {
			case 'initialize':
				return reply({
					result: {
						protocolVersion: '2025-03-26',
						capabilities: { tools: {} },
						serverInfo: { name: 'agentgateway', version: 'mock' }
					}
				});
			case 'tools/list':
				return reply({ result: { tools: visible } });
			case 'tools/call': {
				const params = record(request.params);
				const name = stringValue(params.name);
				const started = now();
				const tool = visible.find(item => item.name === name);
				state.logs.push(toolLog(started, name, tool ? 200 : 403));
				if (!tool) return reply({ error: { code: -32602, message: `Unknown tool: ${name}` } });
				return reply({ result: callDemoTool(name, record(params.arguments), started) });
			}
			default:
				if (stringValue(request.method).startsWith('notifications/')) {
					return new Response(null, { status: 202, headers: sessionHeaders });
				}
				return reply({ result: {} });
		}
	}

	return { handle, state };
}

let backend: ReturnType<typeof createMockBackend> | undefined;

/** The session's mock backend, restored from sessionStorage. */
export function mockFetch(url: string, init?: RequestInit) {
	if (!backend) {
		let stored: MockState | undefined;
		try {
			stored = JSON.parse(sessionStorage.getItem(storageKey) ?? 'null') ?? undefined;
		} catch {}
		backend = createMockBackend(stored, state => {
			try {
				sessionStorage.setItem(storageKey, JSON.stringify(state));
			} catch {}
		});
	}
	return backend.handle(url, init);
}

// --- Chat policies ---

const builtins: Record<string, { pattern: RegExp; entity: string }> = {
	ssn: { pattern: /\b\d{3}-\d{2}-\d{4}\b/g, entity: 'SSN' },
	creditCard: { pattern: /\b(?:\d[ -]?){12,18}\d\b/g, entity: 'CREDIT_CARD' },
	email: { pattern: /[\w.+-]+@[\w-]+(?:\.[\w-]+)+/g, entity: 'EMAIL_ADDRESS' },
	phoneNumber: {
		pattern: /(?:\+?\d{1,2}[\s.-]?)?\(?\b\d{3}\)?[\s.-]?\d{3}[\s.-]?\d{4}\b/g,
		entity: 'PHONE_NUMBER'
	},
	caSin: { pattern: /\b\d{3}[- ]?\d{3}[- ]?\d{3}\b/g, entity: 'CA_SIN' }
};

/** Applies the request regex guards to every message, as the gateway does. */
export function applyGuardrails(guardrails: Json, messages: Json[]) {
	let next = messages.map(message => ({ ...message }));
	for (const guard of array(guardrails.request).map(record)) {
		const regex = record(guard.regex);
		const rules = array(regex.rules).map(record);
		for (const message of next) {
			let content = stringValue(message.content);
			for (const rule of rules) {
				const builtin = builtins[stringValue(rule.builtin)];
				let pattern: RegExp | undefined = builtin?.pattern;
				if (!pattern && typeof rule.pattern === 'string') {
					try {
						pattern = new RegExp(rule.pattern, 'g');
					} catch {}
				}
				if (!pattern) continue;
				pattern.lastIndex = 0;
				if (!pattern.test(content)) continue;
				if (regex.action !== 'mask') {
					const rejection = record(guard.rejection);
					return {
						messages: next,
						rejected: {
							status: typeof rejection.status === 'number' ? rejection.status : 403,
							body:
								stringValue(rejection.body) ||
								'The request was rejected due to inappropriate content'
						}
					};
				}
				content = content.replace(pattern, builtin ? `<${builtin.entity}>` : '<masked>');
			}
			message.content = content;
		}
		next = next.map(message => ({ ...message }));
	}
	return { messages: next, rejected: undefined };
}

async function checkApiKey(
	policy: Json,
	authorization: string | null
): Promise<{ ok: true; name?: string } | { ok: false; message: string }> {
	const mode = stringValue(policy.mode);
	if (!mode || mode === 'permissive') return { ok: true };
	const token = authorization?.replace(/^Bearer\s+/i, '').trim();
	if (!token) {
		return mode === 'strict'
			? { ok: false, message: 'authentication failure: no API Key found' }
			: { ok: true };
	}
	const hash = await sha256KeyHash(token);
	const key = array(policy.keys)
		.map(record)
		.find(item => item.key === token || (hash && item.keyHash === hash));
	if (!key) return { ok: false, message: 'authentication failure: the API Key is invalid' };
	return { ok: true, name: stringValue(record(key.metadata).name) || undefined };
}

/** A token bucket per `requests` limit; false when any bucket is empty. */
export function takeRateLimit(state: MockState, policy: unknown, at: number) {
	const limits = array(policy)
		.map(record)
		.filter(limit => (limit.type ?? 'requests') === 'requests');
	const buckets = limits.map(limit => {
		const id = JSON.stringify(limit);
		const max = Number(limit.maxTokens) || 0;
		const interval = durationMs(limit.fillInterval) || 1000;
		const bucket = state.buckets[id] ?? { tokens: max, at };
		const fills = Math.floor((at - bucket.at) / interval);
		if (fills > 0) {
			bucket.tokens = Math.min(max, bucket.tokens + fills * (Number(limit.tokensPerFill) || max));
			bucket.at += fills * interval;
		}
		state.buckets[id] = bucket;
		return bucket;
	});
	if (buckets.some(bucket => bucket.tokens < 1)) return false;
	for (const bucket of buckets) bucket.tokens -= 1;
	return true;
}

function durationMs(value: unknown) {
	const match = /^(\d+(?:\.\d+)?)(ms|s|m|h)$/.exec(stringValue(value).trim());
	if (!match) return 0;
	return Number(match[1]) * { ms: 1, s: 1000, m: 60_000, h: 3_600_000 }[match[2] as 'ms'];
}

// crypto.randomUUID and crypto.subtle need a secure context, which an iframe on an http page lacks.
function randomId() {
	return Array.from(crypto.getRandomValues(new Uint8Array(16)), byte =>
		byte.toString(16).padStart(2, '0')
	).join('');
}

async function sha256KeyHash(value: string) {
	if (!crypto.subtle) return undefined;
	const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(value));
	return `sha256:${Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('')}`;
}

function matchesPattern(pattern: string, model: string) {
	if (!pattern.includes('*')) return false;
	const [prefix, suffix] = pattern.split('*');
	return model.startsWith(prefix) && model.endsWith(suffix ?? '');
}

function providerName(provider: unknown) {
	if (typeof provider === 'string') return provider.toLowerCase();
	return stringValue(record(provider).reference) || Object.keys(record(provider))[0] || null;
}

// --- MCP ---

const demoTools = [
	{
		name: 'get_time',
		description: 'Returns the current time.',
		inputSchema: { type: 'object', properties: {} }
	},
	{
		name: 'echo',
		description: 'Echoes back the message.',
		inputSchema: {
			type: 'object',
			properties: { message: { type: 'string', description: 'Text to echo' } },
			required: ['message']
		}
	},
	{
		name: 'delete_note',
		description: 'Deletes a note by id.',
		inputSchema: {
			type: 'object',
			properties: { id: { type: 'string', description: 'Note id' } },
			required: ['id']
		}
	}
];

function callDemoTool(name: string, args: Json, at: number) {
	const output =
		name === 'get_time'
			? { time: new Date(at).toISOString() }
			: name === 'echo'
				? { message: stringValue(args.message) }
				: { deleted: stringValue(args.id) };
	return { content: [{ type: 'text', text: JSON.stringify(output) }], structuredContent: output };
}

function mcpRules(policy: unknown) {
	if (policy === undefined || policy === null) return undefined;
	return array(record(policy).rules).map(rule =>
		typeof rule === 'string' ? rule : stringValue(record(rule).expression)
	);
}

/** Supports `true`, `false`, `mcp.tool.name == "x"` and `!=`; any rule that matches allows. */
export function toolAllowed(rules: string[] | undefined, name: string) {
	if (!rules) return true;
	return rules.some(rule => {
		const trimmed = rule.trim();
		if (trimmed === 'true') return true;
		const match = /^mcp\.tool\.name\s*(==|!=)\s*["']([^"']*)["']$/.exec(trimmed);
		if (!match) return false;
		return match[1] === '==' ? name === match[2] : name !== match[2];
	});
}

// --- Logs ---

function chatLog(input: {
	started: number;
	durationMs: number;
	status: number;
	error: string | null;
	model: string;
	provider: string | null;
	prompt: string;
	reply?: string;
	keyName?: string;
}): LogEntry {
	const ok = input.status === 200;
	return {
		id: `mock-${randomId()}`,
		startedAt: new Date(input.started).toISOString(),
		completedAt: new Date(input.started + input.durationMs).toISOString(),
		durationMs: input.durationMs,
		traceId: randomId(),
		httpStatus: input.status,
		error: input.error,
		promptPreview: input.prompt.slice(0, 200),
		turn: { input: 'user', output: ok ? 'assistant' : null },
		genAi: {
			operationName: 'chat',
			providerName: input.provider,
			requestModel: input.model || null,
			responseModel: ok ? input.model : null
		},
		usage: ok ? { inputTokens: 12, outputTokens: 9, totalTokens: 21 } : {},
		cost: null,
		hasPayload: true,
		attributes: input.keyName ? { 'apiKey.name': input.keyName } : undefined,
		payload: {
			requestPrompt: [{ role: 'user', parts: [{ type: 'text', text: input.prompt }] }],
			responseCompletion: input.reply
				? [{ role: 'assistant', parts: [{ type: 'text', text: input.reply }] }]
				: []
		}
	};
}

function toolLog(started: number, tool: string, status: number): LogEntry {
	const durationMs = 20 + Math.floor(Math.random() * 61);
	return {
		id: `mock-${randomId()}`,
		startedAt: new Date(started).toISOString(),
		completedAt: new Date(started + durationMs).toISOString(),
		durationMs,
		httpStatus: status,
		error: status === 200 ? null : `Unknown tool: ${tool}`,
		promptPreview: tool,
		genAi: { operationName: 'execute_tool', providerName: 'mcp', requestModel: tool },
		usage: {},
		cost: null,
		hasPayload: false
	};
}

type LogQuery = {
	limit?: number;
	cursor?: string;
	timeRange?: { from?: string | null; to?: string | null };
	filters?: Record<string, unknown>;
};

function filterLogs(logs: LogEntry[], query: LogQuery) {
	const from = query.timeRange?.from ? Date.parse(query.timeRange.from) : -Infinity;
	const to = query.timeRange?.to ? Date.parse(query.timeRange.to) : Infinity;
	const filters = record(query.filters);
	const oneOf = (field: string, value: unknown) => {
		const allowed = array(filters[field]);
		return !allowed.length || allowed.includes(value);
	};
	return logs.filter(log => {
		const at = Date.parse(log.startedAt);
		return (
			at >= from &&
			at <= to &&
			oneOf('httpStatus', log.httpStatus) &&
			oneOf('provider', log.genAi.providerName) &&
			oneOf('requestModel', log.genAi.requestModel) &&
			oneOf('responseModel', log.genAi.responseModel) &&
			(!filters.traceId || filters.traceId === log.traceId)
		);
	});
}

export function searchLogs(logs: LogEntry[], query: LogQuery) {
	const matching = filterLogs(logs, query).reverse();
	const offset = Number(query.cursor) || 0;
	const limit = query.limit ?? 50;
	const page = matching.slice(offset, offset + limit).map(({ payload: _payload, ...log }) => log);
	return {
		logs: page,
		nextCursor: offset + limit < matching.length ? String(offset + limit) : null
	};
}

const groupFields: Record<string, (log: LogEntry) => unknown> = {
	provider: log => log.genAi.providerName ?? null,
	requestModel: log => log.genAi.requestModel ?? null,
	responseModel: log => log.genAi.responseModel ?? null,
	httpStatus: log => log.httpStatus ?? null
};

function totals(logs: LogEntry[]) {
	const sum = (pick: (log: LogEntry) => number | null | undefined) =>
		logs.reduce((total, log) => total + (pick(log) ?? 0), 0);
	return {
		requests: logs.length,
		inputTokens: sum(log => log.usage.inputTokens),
		outputTokens: sum(log => log.usage.outputTokens),
		totalTokens: sum(log => log.usage.totalTokens),
		cost: null,
		errors: logs.filter(log => (log.httpStatus ?? 0) >= 400).length,
		durationMs: sum(log => log.durationMs),
		ttftRequests: 0,
		ttftMs: 0,
		maxTtftMs: 0,
		generationTokens: sum(log => log.usage.outputTokens),
		generationMs: sum(log => log.durationMs),
		cacheReadTokens: 0,
		cacheWriteTokens: 0,
		reasoningTokens: 0
	};
}

export function analyticsSummary(
	logs: LogEntry[],
	query: LogQuery & {
		groupBy?: Array<{ field: string }>;
		bucketCount?: number;
		bucketSeconds?: number;
	},
	at: number
) {
	const to = query.timeRange?.to ? Date.parse(query.timeRange.to) : at;
	const from = query.timeRange?.from ? Date.parse(query.timeRange.from) : to - 3_600_000;
	const matching = filterLogs(logs, query);
	const fields = (query.groupBy ?? []).map(group => group.field).filter(f => f in groupFields);
	const groupOf = (log: LogEntry) =>
		Object.fromEntries(fields.map(field => [field, groupFields[field](log)]));
	const grouped = new Map<string, { group: Json; logs: LogEntry[] }>();
	const bucketSeconds =
		query.bucketSeconds ??
		Math.max(60, Math.ceil((to - from) / 1000 / Math.max(1, query.bucketCount ?? 12)));
	const buckets = new Map<string, { start: string; group: Json; logs: LogEntry[] }>();
	for (const log of matching) {
		const group = groupOf(log);
		const key = JSON.stringify(group);
		const entry = grouped.get(key) ?? { group, logs: [] };
		entry.logs.push(log);
		grouped.set(key, entry);
		const start =
			from +
			Math.floor((Date.parse(log.startedAt) - from) / 1000 / bucketSeconds) * bucketSeconds * 1000;
		const bucketKey = `${start}|${key}`;
		const bucket = buckets.get(bucketKey) ?? {
			start: new Date(start).toISOString(),
			group,
			logs: []
		};
		bucket.logs.push(log);
		buckets.set(bucketKey, bucket);
	}
	if (!fields.length && !grouped.size) grouped.set('{}', { group: {}, logs: [] });
	const options = (pick: (log: LogEntry) => unknown) => [
		...new Set(logs.map(pick).filter((value): value is string => typeof value === 'string'))
	];
	return {
		timeRange: { from: new Date(from).toISOString(), to: new Date(to).toISOString() },
		bucketSeconds,
		buckets: [...buckets.values()].map(bucket => ({
			start: bucket.start,
			group: bucket.group,
			...totals(bucket.logs)
		})),
		groups: [...grouped.values()].map(entry => ({ group: entry.group, ...totals(entry.logs) })),
		filterOptions: {
			provider: options(groupFields.provider),
			requestModel: options(groupFields.requestModel),
			responseModel: options(groupFields.responseModel)
		}
	};
}

/** Token budgets on virtual keys, filled by the keys' logged requests. */
function budgetStatus(config: Json, logs: LogEntry[], at: number) {
	const keys = array(record(record(record(config.llm).policies).apiKey).keys).map(record);
	const budgets = keys.flatMap(key => {
		const keyName = stringValue(record(key.metadata).name);
		return array(key.budgets)
			.map(record)
			.map(budget => {
				const limit = record(budget.limit);
				const used = logs
					.filter(log => record(log.attributes)['apiKey.name'] === keyName)
					.reduce((total, log) => total + (log.usage.totalTokens ?? 0), 0);
				const amount = Number(limit.amount) || 0;
				const unit = limit.unit === 'Tokens' ? 'Tokens' : 'USD';
				const tokens = unit === 'Tokens' ? used : 0;
				return {
					apiKeyName: keyName,
					name: stringValue(budget.name),
					limit: { unit, amount: String(amount) },
					usage: {
						used: String(tokens),
						remaining: String(Math.max(0, amount - tokens)),
						exceeded: tokens >= amount
					},
					window: { start: 0, end: null, durationMs: null, expired: false },
					onBudgetExceeded: budget.onBudgetExceeded === 'Block' ? 'Block' : 'Audit',
					updatedAt: at
				};
			});
	});
	return { observedAt: at, budgets };
}

// --- Config resources (as tests/fixtures.ts) ---

function runtime(config: Json) {
	return {
		build: {
			version: 'mock',
			gitRevision: 'mock',
			rustVersion: 'mock',
			buildProfile: 'mock',
			buildTarget: 'browser'
		},
		ui: { gatewayMode: 'standalone', configStoreMode: 'file' },
		config: {
			llm: Boolean(config.llm),
			mcp: Boolean(config.mcp),
			ui: 'ui' in config,
			traffic:
				array(config.binds).length > 0 ||
				['gateways', 'routes', 'tcpRoutes'].some(key => key in config),
			binds: array(config.binds).length > 0,
			database: Boolean(record(config.config).database),
			endpoints: {
				...(config.llm ? { llm: listener(config.llm, 4000) } : {}),
				...(config.mcp ? { mcp: listener(config.mcp, 3000) } : {})
			}
		},
		configReload: { synchronized: true, lastError: null }
	};
}

function listener(surface: unknown, defaultPort: number) {
	return { kind: 'listener', port: Number(record(surface).port) || defaultPort, scheme: 'http' };
}

const mcpResourceId = (name: string, endpoint?: string) =>
	endpoint ? `${endpoint}:${name}` : name;
const keyId = (key: unknown, index: number) =>
	stringValue(record(record(key).metadata)['agentgateway.dev/id']) || `@index:${index}`;

export function fileResources(config: Json, filter?: string) {
	const llm = record(config.llm);
	const mcp = record(config.mcp);
	const lists = Object.entries({
		'llm.model': array(llm.models),
		'llm.virtualModel': array(llm.virtualModels),
		'llm.provider': array(llm.providers)
	}).flatMap(([kind, items]) =>
		items.map(value => ({
			kind,
			id:
				(kind === 'llm.model' && stringValue(record(value).id)) || stringValue(record(value).name),
			source: 'file',
			value
		}))
	);
	const mcpResources = [mcp, ...array(mcp.endpoints).map(record)].flatMap(group => {
		const endpoint = stringValue(group.path).replace(/\/+$/, '') || undefined;
		const fields = endpoint ? mcpSettingsFields.slice(2) : mcpSettingsFields;
		const settings = Object.fromEntries(
			fields.filter(field => Object.hasOwn(group, field)).map(field => [field, group[field]])
		);
		return [
			...array(group.targets).map(item => ({
				kind: 'mcp.target',
				id: mcpResourceId(stringValue(record(item).name), endpoint),
				source: 'file',
				value: { ...record(item), endpoint } as unknown
			})),
			...Object.entries(record(group.policies)).map(([name, value]) => ({
				kind: 'mcp.policy',
				id: mcpResourceId(name, endpoint),
				source: 'file',
				value
			})),
			...(Object.keys(settings).length
				? [
						{
							kind: 'mcp.settings',
							id: endpoint ?? 'default',
							source: 'file',
							value: endpoint ? { ...settings, endpoint } : settings
						}
					]
				: [])
		];
	});
	const llmSettings = Object.fromEntries(
		llmSettingsFields.filter(field => Object.hasOwn(llm, field)).map(field => [field, llm[field]])
	);
	const gateways = Object.entries(record(config.gateways)).map(([id, value]) => ({
		kind: 'traffic.gateway',
		id,
		source: 'file',
		value: { ...record(value), name: id }
	}));
	const routes = (['routes', 'tcpRoutes'] as const).flatMap(field =>
		array(config[field]).map(value => ({
			kind: field === 'routes' ? 'traffic.route' : 'traffic.tcpRoute',
			id: stringValue(record(value).name),
			source: 'file',
			value
		}))
	);
	// As the gateway does, the API key policy lists its keys as resources of their own.
	const llmPolicies = Object.entries(record(llm.policies)).map(([id, value]) => {
		const { keys: _keys, ...policy } = record(value);
		return { kind: 'llm.policy', id, source: 'file', value: id === 'apiKey' ? policy : value };
	});
	const apiKeys = array(record(record(llm.policies).apiKey).keys).map((value, index) => ({
		kind: 'llm.apiKey',
		id: keyId(value, index),
		source: 'file',
		value
	}));
	const frontendPolicies = Object.entries(record(config.frontendPolicies)).map(([id, value]) => ({
		kind: 'frontend.policy',
		id,
		source: 'file',
		value
	}));
	const resources = [
		...lists,
		...(Object.keys(llmSettings).length
			? [{ kind: 'llm.settings', id: 'default', source: 'file', value: llmSettings }]
			: []),
		...llmPolicies,
		...apiKeys,
		...mcpResources,
		...gateways,
		...routes,
		...frontendPolicies
	];
	return resources.filter(resource => !filter || resource.kind === filter);
}

/** Upserts one resource and returns it as the gateway reports it. */
export function upsertResource(
	config: Json,
	kind: string,
	input: unknown,
	previousId: string | undefined,
	at: number
) {
	const value = structuredClone(record(input));
	const resource = (id: string, saved: unknown = value) => ({
		kind,
		id,
		source: 'file',
		value: saved
	});
	if (kind === 'llm.provider') {
		upsertList(ensureRecord(config, 'llm'), 'providers', value, previousId);
		return resource(stringValue(value.name));
	}
	if (kind === 'llm.model') {
		const identity = (item: Json) => stringValue(item.id) || stringValue(item.name);
		upsertList(ensureRecord(config, 'llm'), 'models', value, previousId, identity);
		return resource(identity(value));
	}
	if (kind === 'llm.virtualModel') {
		upsertList(ensureRecord(config, 'llm'), 'virtualModels', value, previousId);
		return resource(stringValue(value.name));
	}
	if (kind === 'mcp.target') {
		const { endpoint: _endpoint, ...target } = value;
		upsertList(ensureRecord(config, 'mcp'), 'targets', target, previousId);
		return resource(stringValue(value.name));
	}
	if (kind.endsWith('.policy')) {
		if (!previousId) throw new Error(`${kind} writes require an id`);
		const section = kind === 'frontend.policy' ? config : ensureRecord(config, kind.split('.')[0]);
		const policies = ensureRecord(
			section,
			kind === 'frontend.policy' ? 'frontendPolicies' : 'policies'
		);
		// Policies may be arrays (localRateLimit); the API key policy keeps its keys.
		const policy = Array.isArray(input) ? structuredClone(input) : value;
		policies[previousId] =
			kind === 'llm.policy' && previousId === 'apiKey'
				? { ...value, keys: record(policies.apiKey).keys ?? [] }
				: policy;
		return resource(previousId, policy);
	}
	if (kind === 'llm.apiKey') {
		const policy = ensureRecord(ensureRecord(ensureRecord(config, 'llm'), 'policies'), 'apiKey');
		const keys = ensureArray(policy, 'keys');
		const index = previousId ? keys.findIndex((key, i) => keyId(key, i) === previousId) : -1;
		const id = previousId ?? `key-${randomId().slice(0, 8)}`;
		if (!id.startsWith('@index:')) {
			value.metadata = {
				...record(value.metadata),
				'agentgateway.dev/id': id,
				'agentgateway.dev/createdAt': Math.floor(at / 1000)
			};
		}
		// The gateway generates a key when neither `key` nor `keyHash` is set, and returns it once.
		let generated: string | undefined;
		if (value.key === undefined && value.keyHash === undefined) {
			generated = `agw_sk_${randomId()}`;
			value.key = generated;
		}
		if (index >= 0) keys[index] = value;
		else keys.push(value);
		return resource(id, generated ? { ...value, keyHash: 'sha256:generated' } : value);
	}
	if (kind === 'llm.settings') {
		const llm = ensureRecord(config, 'llm');
		for (const field of llmSettingsFields) {
			if (value[field] === undefined) delete llm[field];
			else llm[field] = value[field];
		}
		return resource('default');
	}
	if (kind === 'mcp.settings') {
		const mcp = ensureRecord(config, 'mcp');
		const endpoint = stringValue(value.endpoint);
		let settings = mcp;
		if (endpoint) {
			const endpoints = ensureArray(mcp, 'endpoints');
			const existing = endpoints.map(record).find(group => group.path === endpoint);
			settings = existing ?? { path: endpoint };
			if (!existing) endpoints.push(settings);
		}
		for (const field of endpoint ? mcpSettingsFields.slice(2) : mcpSettingsFields) {
			if (value[field] === undefined) delete settings[field];
			else settings[field] = value[field];
		}
		return resource(endpoint || 'default');
	}
	if (kind === 'traffic.gateway') {
		const name = stringValue(value.name);
		if (!name) throw new Error('traffic.gateway writes require a name');
		const gateways = ensureRecord(config, 'gateways');
		if (previousId && previousId !== name) delete gateways[previousId];
		const { name: _name, ...gateway } = value;
		gateways[name] = gateway;
		return resource(name);
	}
	if (kind === 'traffic.route' || kind === 'traffic.tcpRoute') {
		const name = stringValue(value.name);
		if (!name) throw new Error(`${kind} writes require a name`);
		upsertList(config, kind === 'traffic.route' ? 'routes' : 'tcpRoutes', value, previousId);
		return resource(name);
	}
	throw new Error(`The mock gateway cannot write ${kind} resources.`);
}

export function deleteResource(config: Json, kind: string, id: string) {
	const llm = record(config.llm);
	const without = (
		parent: Json,
		field: string,
		identity = (item: Json) => stringValue(item.name)
	) => {
		parent[field] = array(parent[field]).filter(item => identity(record(item)) !== id);
	};
	if (kind === 'llm.provider') return without(llm, 'providers');
	if (kind === 'llm.model')
		return without(llm, 'models', item => stringValue(item.id) || stringValue(item.name));
	if (kind === 'llm.virtualModel') return without(llm, 'virtualModels');
	if (kind === 'mcp.target') return without(record(config.mcp), 'targets');
	if (kind === 'frontend.policy') {
		delete record(config.frontendPolicies)[id];
		return;
	}
	if (kind.endsWith('.policy')) {
		delete record(record(config[kind.split('.')[0]]).policies)[id];
		return;
	}
	if (kind === 'llm.apiKey') {
		const policy = record(record(llm.policies).apiKey);
		policy.keys = array(policy.keys).filter((key, index) => keyId(key, index) !== id);
		return;
	}
	if (kind === 'traffic.gateway') {
		delete record(config.gateways)[id];
		return;
	}
	if (kind === 'traffic.route') return without(config, 'routes');
	if (kind === 'traffic.tcpRoute') return without(config, 'tcpRoutes');
}

function upsertList(
	parent: Json,
	field: string,
	value: Json,
	previousId?: string,
	identity: (item: Json) => string = item => stringValue(item.name)
) {
	const values = ensureArray(parent, field);
	const lookup = previousId ?? identity(value);
	const index = values.findIndex(item => identity(record(item)) === lookup);
	if (index >= 0) values[index] = value;
	else values.push(value);
}

// --- Helpers ---

function json(body: unknown, headers: Record<string, string> = {}) {
	return new Response(JSON.stringify(body), {
		status: 200,
		headers: { 'Content-Type': 'application/json', ...headers }
	});
}

function text(status: number, body: string) {
	return new Response(body, { status, headers: { 'Content-Type': 'text/plain' } });
}

function notImplemented(method: string, path: string) {
	return text(501, `The in-browser demo does not support ${method} ${path}.`);
}

function parse(body: string): Json {
	try {
		return record(JSON.parse(body));
	} catch {
		return {};
	}
}

function ensureRecord(parent: Json, field: string) {
	const existing = record(parent[field]);
	parent[field] = existing;
	return existing;
}

function ensureArray(parent: Json, field: string) {
	const existing = array(parent[field]);
	parent[field] = existing;
	return existing;
}

function record(value: unknown): Json {
	return value && typeof value === 'object' && !Array.isArray(value) ? (value as Json) : {};
}

function array(value: unknown): unknown[] {
	return Array.isArray(value) ? value : [];
}

function stringValue(value: unknown) {
	return typeof value === 'string' ? value : '';
}
