import type { Page, Route } from '@playwright/test';
import { dump, load } from 'js-yaml';

import { llmSettingsFields, mcpSettingsFields } from '@/config';
import type { DumpModel, StoresDump } from '@/gateway-admin';
import { mcpResourceId, trimTrailingSlash } from '@/mcp';

export type TestConfig = Record<string, unknown>;

export function unconfiguredConfig(): TestConfig {
	return {
		config: {
			logging: {
				database: {
					url: 'sqlite:///tmp/gw-logs.db'
				}
			}
		}
	};
}

export function emptyConfig(): TestConfig {
	return {
		...unconfiguredConfig(),
		binds: [],
		llm: {
			port: 4000,
			models: [],
			providers: [],
			virtualModels: [],
			policies: {
				cors: {
					allowOrigins: ['http://127.0.0.1:19100'],
					allowHeaders: ['*'],
					allowMethods: ['GET', 'POST']
				}
			}
		},
		mcp: {
			targets: [],
			policies: {
				cors: {
					allowOrigins: ['http://127.0.0.1:19100'],
					allowHeaders: ['*'],
					allowMethods: ['GET', 'POST'],
					exposeHeaders: ['Mcp-Session-Id']
				}
			}
		}
	};
}

export function populatedConfig(): TestConfig {
	return {
		...emptyConfig(),
		llm: {
			port: 4000,
			providers: [
				{
					name: 'openai-shared',
					provider: 'openai',
					params: {
						apiKey: '$OPENAI_API_KEY'
					}
				}
			],
			models: [
				{
					name: 'openai/*',
					provider: 'openai',
					params: {
						apiKey: '$OPENAI_API_KEY'
					},
					transformation: {
						model: 'llmRequest.model.stripPrefix("openai/")'
					}
				},
				{
					name: 'anthropic/*',
					provider: 'anthropic',
					params: {
						apiKey: '$ANTHROPIC_API_KEY'
					},
					transformation: {
						model: 'llmRequest.model.stripPrefix("anthropic/")'
					}
				},
				{
					name: 'fast',
					provider: {
						reference: 'openai-shared'
					},
					params: {
						model: 'gpt-5.4-nano'
					}
				}
			],
			virtualModels: [
				{
					name: 'resilient',
					routing: {
						failover: {
							targets: [
								{ model: 'openai/gpt-5.4-nano', priority: 0 },
								{ model: 'anthropic/claude-haiku-4-5', priority: 1 }
							]
						}
					}
				}
			],
			policies: {
				cors: {
					allowOrigins: ['http://127.0.0.1:19100'],
					allowHeaders: ['*'],
					allowMethods: ['GET', 'POST']
				},
				apiKey: {
					keys: [
						{
							key: 'agw_sk_testkey123456789',
							metadata: {
								name: 'Test key',
								owner: 'platform'
							}
						}
					],
					mode: 'optional',
					location: {
						header: {
							name: 'authorization',
							prefix: 'Bearer '
						}
					}
				}
			}
		},
		mcp: {
			targets: [
				{
					name: 'everything',
					mcp: {
						host: 'http://localhost:3001/mcp'
					}
				}
			],
			policies: {
				cors: {
					allowOrigins: ['http://127.0.0.1:19100'],
					allowHeaders: ['*'],
					allowMethods: ['GET', 'POST'],
					exposeHeaders: ['Mcp-Session-Id']
				}
			}
		},
		binds: [
			{
				port: 8080,
				listeners: [
					{
						name: 'public-http',
						hostname: 'example.com',
						protocol: 'HTTP',
						routes: [
							{
								name: 'api',
								hostnames: ['example.com'],
								matches: [{ path: { pathPrefix: '/api' } }],
								backends: [{ host: 'localhost:9000' }]
							},
							{
								name: 'legacy-ai',
								hostnames: ['legacy.example.com'],
								matches: [{ path: { pathPrefix: '/' } }],
								backends: [{ ai: { name: 'legacy', provider: { openAI: {} } } }]
							}
						]
					}
				]
			},
			{
				port: 9090,
				listeners: [
					{
						name: 'tcp',
						hostname: 'tcp.example.com',
						protocol: 'TCP',
						tcpRoutes: [
							{
								name: 'tcp-main',
								hostnames: ['tcp.example.com'],
								backends: [{ host: 'localhost:3306' }]
							}
						]
					}
				]
			}
		]
	};
}

export function sameOriginGatewayConfig(): TestConfig {
	const config = populatedConfig();
	config.gateways = {
		public: {
			port: 8080
		}
	};
	config.ui = {
		gateways: ['public']
	};

	const llm = config.llm as Record<string, unknown>;
	llm.gateways = ['public'];
	delete llm.port;
	const llmPolicies = llm.policies as Record<string, unknown> | undefined;
	delete llmPolicies?.cors;

	const mcp = config.mcp as Record<string, unknown>;
	mcp.gateways = ['public'];
	delete mcp.port;
	const mcpPolicies = mcp.policies as Record<string, unknown> | undefined;
	delete mcpPolicies?.cors;

	return config;
}

export function implicitDefaultGatewayConfig(): TestConfig {
	const config = populatedConfig();
	config.gateways = {
		default: {
			port: 8080
		}
	};
	config.ui = {};

	const llm = config.llm as Record<string, unknown>;
	delete llm.gateways;
	delete llm.port;
	delete llm.tls;
	const llmPolicies = llm.policies as Record<string, unknown> | undefined;
	delete llmPolicies?.cors;

	const mcp = config.mcp as Record<string, unknown>;
	delete mcp.gateways;
	delete mcp.port;
	const mcpPolicies = mcp.policies as Record<string, unknown> | undefined;
	delete mcpPolicies?.cors;

	return config;
}

// Key formats follow the controller golden files in
// controller/pkg/agentgateway/translator/testdata/models/.
export function xdsDumpModels(): DumpModel[] {
	const listenerKey = 'default/model-gateway.llm';
	return [
		{
			listenerKey,
			key: 'default/gpt-4o.llm',
			name: 'gpt-4o',
			routerKey: '',
			kind: {
				concrete: {
					name: 'gpt-4o',
					created: 1783641600,
					visibility: 'public',
					headerMatches: [],
					backend: { weight: 1, backend: 'default/gpt-4o/backend.llm' },
					policies: { llm: {} },
					backendPolicies: []
				}
			}
		},
		{
			listenerKey,
			key: 'default/llama.llm',
			name: 'llama',
			routerKey: '',
			kind: {
				concrete: {
					name: 'llama',
					created: 1783641600,
					visibility: 'internal',
					headerMatches: [],
					backend: { weight: 1, backend: 'default/llama/backend.llm' },
					policies: { llm: {} },
					backendPolicies: []
				}
			}
		},
		{
			listenerKey,
			key: 'default/smart.llm',
			name: 'smart',
			routerKey: '',
			kind: {
				virtual: {
					name: 'smart',
					created: 1783641600,
					llmPolicy: {},
					routing: {
						weighted: [
							{ model: 'gpt-4o', weight: 80 },
							{ model: 'does-not-exist', weight: 20, invalid: true }
						]
					}
				}
			}
		},
		{
			listenerKey,
			key: 'default/tiered.llm',
			name: 'tiered',
			routerKey: '',
			kind: {
				virtual: {
					name: 'tiered',
					created: 1783641600,
					llmPolicy: {},
					routing: {
						conditional: [
							{ model: 'gpt-4o', when: 'request.headers["x-tier"] == "premium"' },
							{ model: 'llama', when: null }
						]
					}
				}
			}
		},
		{
			listenerKey,
			key: 'default/resilient.llm',
			name: 'resilient',
			routerKey: '',
			kind: {
				virtual: {
					name: 'resilient',
					created: 1783641600,
					llmPolicy: {},
					routing: {
						failover: { backend: { weight: 1, backend: 'default/resilient/backend.llm' } }
					}
				}
			}
		}
	];
}

// `match.model` may be a wildcard (`gpt-*`, `*-latest`, `*`) and visibility defaults to Public,
// so a public pattern is a normal dump entry.
export function xdsWildcardModel(): DumpModel {
	return {
		listenerKey: 'default/model-gateway.llm',
		key: 'default/gpt-5-any.llm',
		name: 'gpt-5-*',
		routerKey: '',
		kind: {
			concrete: {
				name: 'gpt-5-*',
				created: 1783641600,
				visibility: 'public',
				headerMatches: [],
				backend: { weight: 1, backend: 'default/gpt-5-any/backend.llm' },
				policies: { llm: {} },
				backendPolicies: []
			}
		}
	};
}

export function xdsDump(models: DumpModel[] = xdsDumpModels()): StoresDump {
	return {
		workloads: [],
		services: [],
		binds: [],
		routes: { httpMesh: {}, tcpMesh: {}, routeGroups: {} },
		policies: [],
		backends: [],
		models
	};
}

async function mockAnalyticsSummary(route: Route) {
	const now = new Date('2025-01-01T00:00:00.000Z');
	await json(route, {
		timeRange: {
			from: new Date(now.getTime() - 60 * 60 * 1000).toISOString(),
			to: now.toISOString()
		},
		bucketSeconds: 900,
		buckets: [
			{
				start: new Date(now.getTime() - 15 * 60 * 1000).toISOString(),
				group: { requestModel: 'resilient' },
				errors: 0,
				durationMs: 3500,
				inputTokens: 120,
				outputTokens: 220,
				totalTokens: 340,
				cost: 0.0042,
				requests: 7
			}
		],
		groups: [
			{
				group: { requestModel: 'resilient' },
				errors: 0,
				durationMs: 3500,
				inputTokens: 120,
				outputTokens: 220,
				totalTokens: 340,
				cost: 0.0042,
				requests: 7
			}
		]
	});
}

export async function mockXdsGateway(page: Page, dump: StoresDump = xdsDump()) {
	const writeRequests: string[] = [];
	page.on('request', request => {
		const path = new URL(request.url()).pathname;
		if (request.method() === 'POST' && path === '/api/logs/analytics/summary') return;
		if (request.method() !== 'GET' && request.method() !== 'HEAD') {
			writeRequests.push(`${request.method()} ${path}`);
		}
	});

	await page.route('**/api/logs/analytics/summary', mockAnalyticsSummary);

	await page.route('**/api/runtime', async route => {
		await json(route, {
			build: {
				version: 'test',
				gitRevision: 'test',
				rustVersion: 'test',
				buildProfile: 'test',
				buildTarget: 'test'
			},
			ui: { gatewayMode: 'xds', configStoreMode: 'file' },
			configReload: { synchronized: true, lastError: null }
		});
	});

	await page.route('**/config_dump', async route => {
		await json(route, dump);
	});

	return { writeRequests };
}

export function fileResources(config: TestConfig, filter?: string) {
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
		const endpoint = trimTrailingSlash(stringValue(group.path)) || undefined;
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
	const gateways = Object.entries(record(config.gateways)).map(([id, value]) => ({
		kind: 'traffic.gateway',
		id,
		source: 'file',
		value
	}));
	// As the gateway does, the API key policy lists its keys as resources of their own.
	const llmPolicies = Object.entries(record(llm.policies)).map(([id, value]) => {
		const { keys: _keys, ...policy } = record(value);
		return { kind: 'llm.policy', id, source: 'file', value: id === 'apiKey' ? policy : value };
	});
	const apiKeys = (kind: string, values: unknown) =>
		array(values).map((value, index) => ({
			kind,
			id: stringValue(record(record(value).metadata)['agentgateway.dev/id']) || `@index:${index}`,
			source: 'file',
			value
		}));
	const frontendPolicies = Object.entries(record(config.frontendPolicies)).map(([id, value]) => ({
		kind: 'frontend.policy',
		id,
		source: 'file',
		value
	}));
	const llmSettings = Object.fromEntries(
		llmSettingsFields.filter(field => Object.hasOwn(llm, field)).map(field => [field, llm[field]])
	);
	const resources = [
		...(Object.keys(llmSettings).length
			? [{ kind: 'llm.settings', id: 'default', value: llmSettings, source: 'file' }]
			: []),
		...lists,
		...llmPolicies,
		...apiKeys('llm.apiKey', record(record(llm.policies).apiKey).keys),
		...apiKeys('identity.apiKey', config.apiKeys),
		...mcpResources,
		...gateways,
		...frontendPolicies
	];
	return resources.filter(resource => !filter || resource.kind === filter);
}

/** Where the browser reaches the LLM and MCP surfaces, as the gateway reports it in the runtime. */
export function runtimeEndpoints(config: TestConfig) {
	const ui = record(config.ui);
	const gateways = record(config.gateways);
	const refs = (surface: Record<string, unknown>, implicitDefault: boolean) => {
		const listed = [surface.gateways].flat().filter(ref => typeof ref === 'string');
		return listed.length || !implicitDefault ? listed : ['default'];
	};
	const bound = (names: string[]) => names.filter(name => name.split('/')[0] in gateways);
	const uiGateways = config.ui ? bound(refs(ui, true)) : [];
	const endpoint = (section: string, defaultPort: number) => {
		if (!config[section]) return undefined;
		const surface = record(config[section]);
		const tls = Boolean(surface.tls);
		const own = bound(refs(surface, surface.port == null && !tls));
		const shared = own.find(name => uiGateways.includes(name));
		if (shared) {
			const port = record(gateways[shared.split('/')[0]]).port;
			return { kind: 'sameOrigin', basePath: stringValue(ui.basePath), port };
		}
		const gateway = record(gateways[own[0]?.split('/')[0]]);
		return {
			kind: 'listener',
			port: gateway.port ?? surface.port ?? defaultPort,
			scheme: (own.length ? gateway.tls : tls) ? 'https' : 'http'
		};
	};
	return { llm: endpoint('llm', 4000), mcp: endpoint('mcp', 3000) };
}

export async function mockGateway(page: Page, initialConfig: TestConfig = populatedConfig()) {
	let config = structuredClone(initialConfig);
	let rawConfig: string | null = null;
	const postedConfigs: TestConfig[] = [];
	const postedRawConfigs: string[] = [];
	const chatRequests: Array<Record<string, unknown>> = [];
	const chatUrls: string[] = [];
	const mcpRequests: Array<Record<string, unknown>> = [];
	const mcpUrls: string[] = [];
	const mcpHeaders: Array<Record<string, string>> = [];
	let configStoreMode: 'file' | 'hybrid' = 'file';

	await page.route('**/api/runtime', async route => {
		await json(route, {
			build: {
				version: 'test',
				gitRevision: 'test',
				rustVersion: 'test',
				buildProfile: 'test',
				buildTarget: 'test'
			},
			ui: { gatewayMode: 'standalone', configStoreMode },
			config: {
				llm: Boolean(config.llm),
				mcp: Boolean(config.mcp),
				ui: 'ui' in config,
				traffic:
					array(config.binds).length > 0 ||
					['gateways', 'routes', 'tcpRoutes'].some(key => key in config),
				binds: array(config.binds).length > 0,
				database: Boolean(record(config.config).database),
				endpoints: runtimeEndpoints(config)
			},
			configReload: { synchronized: true, lastError: null }
		});
	});

	await page.route(/\/api\/config(?:\?waitForReload=true)?$/, async route => {
		if (route.request().method() === 'GET') {
			await json(route, config);
			return;
		}
		if (route.request().method() === 'POST') {
			config = route.request().postDataJSON() as TestConfig;
			rawConfig = null;
			postedConfigs.push(structuredClone(config));
			await json(route, { status: 'ok', message: 'saved' });
			return;
		}
		await route.fallback();
	});

	// The raw editor reads and writes the file text; the gateway validates it before saving.
	await page.route(/\/api\/config\/raw(?:\?waitForReload=true)?$/, async route => {
		if (route.request().method() === 'GET') {
			await route.fulfill({
				status: 200,
				contentType: 'text/plain',
				body: rawConfig ?? dump(config, { noRefs: true })
			});
			return;
		}
		if (route.request().method() === 'POST') {
			// Cross-origin YAML writes require a CORS preflight.
			const contentType = route.request().headers()['content-type'] ?? '';
			if (!contentType.startsWith('application/yaml')) {
				await route.fulfill({ status: 415, body: 'unsupported media type' });
				return;
			}
			rawConfig = route.request().postData() ?? '';
			config = load(rawConfig) as TestConfig;
			postedRawConfigs.push(rawConfig);
			postedConfigs.push(structuredClone(config));
			await json(route, { status: 'ok', message: 'saved' });
			return;
		}
		await route.fallback();
	});

	await page.route('**/api/config/resources**', async route => {
		const path = new URL(route.request().url()).pathname;
		const suffix = path.split('/api/config/resources')[1] ?? '';
		const [kind, id] = suffix.split('/').filter(Boolean).map(decodeURIComponent);
		if (route.request().method() === 'GET') {
			await json(route, { resources: fileResources(config, kind) });
			return;
		}
		if (route.request().method() === 'PUT') {
			const body = route.request().postDataJSON() as {
				value?: unknown;
				resources?: Array<{ value: unknown }>;
			};
			const values = body.resources?.map(resource => resource.value) ?? [body.value];
			for (const value of values) {
				if (kind && value !== undefined) upsertFileConfigResource(config, kind, value, id);
			}
			postedConfigs.push(structuredClone(config));
			await json(route, { resources: [] });
			return;
		}
		if (route.request().method() === 'DELETE' && kind && id) {
			deleteFileConfigResource(config, kind, id);
			postedConfigs.push(structuredClone(config));
			await json(route, { status: 'ok', message: 'deleted' });
			return;
		}
		await route.fallback();
	});

	await page.route('**/api/logs/search', async route => {
		await json(route, {
			logs: [
				{
					id: 'log-1',
					startedAt: new Date(Date.now() - 1500).toISOString(),
					completedAt: new Date().toISOString(),
					durationMs: 321,
					traceId: 'trace-123456789',
					spanId: 'span-1',
					httpStatus: 200,
					error: null,
					promptPreview: 'Summarize the result.',
					turn: { input: 'toolResult', output: 'assistant' },
					genAi: {
						providerName: 'anthropic',
						requestModel: 'resilient',
						responseModel: 'claude-haiku-4-5'
					},
					usage: {
						inputTokens: 12,
						outputTokens: 18,
						totalTokens: 30
					},
					cost: 0.0005,
					hasPayload: true
				}
			],
			nextCursor: null
		});
	});

	await page.route('**/api/logs/get', async route => {
		await json(route, {
			log: {
				id: 'log-1',
				startedAt: new Date(Date.now() - 1500).toISOString(),
				completedAt: new Date().toISOString(),
				durationMs: 321,
				traceId: 'trace-123456789',
				spanId: 'span-1',
				httpStatus: 200,
				error: null,
				turn: { input: 'toolResult', output: 'assistant' },
				genAi: {
					providerName: 'anthropic',
					requestModel: 'resilient',
					responseModel: 'claude-haiku-4-5'
				},
				usage: {
					inputTokens: 12,
					outputTokens: 18,
					totalTokens: 30
				},
				cost: 0.0005,
				hasPayload: true,
				payload: {
					requestPrompt: [
						{
							role: 'system',
							parts: [
								{
									type: 'text',
									text: `# Instructions

${Array.from({ length: 24 }, (_, index) => `/workspace/path-${index + 1}`).join('\n')}

[docs](https://example.invalid/docs) ![probe](https://example.invalid/pixel)
<img src="x" onerror="window.__logMarkdownProbe = 1">raw-html-probe<script>window.__logMarkdownProbe = 1</script>`
								}
							]
						},
						{ role: 'user', parts: [{ type: 'text', text: 'Summarize the result.' }] },
						{
							role: 'assistant',
							parts: [
								{ type: 'text', text: 'I’ll look that up.' },
								{
									type: 'toolCall',
									id: 'call-1',
									name: 'lookup',
									arguments: 'line one\nline two'
								},
								{
									type: 'reasoning',
									content: {
										summary: [{ type: 'summary_text', text: 'Checking the source' }],
										encrypted_content: 'ignored-when-summary-is-present'
									}
								},
								{
									type: 'reasoning',
									content: { summary: [], encrypted_content: 'AQIDBA' }
								}
							]
						},
						{
							role: 'user',
							parts: [
								{
									type: 'toolResult',
									id: 'call-1',
									name: 'lookup',
									content: { answer: 'ok' },
									isError: false
								}
							]
						}
					],
					responseCompletion: [{ role: 'assistant', parts: [{ type: 'text', text: '**pong**' }] }]
				}
			}
		});
	});

	await page.route('**/api/logs/analytics/summary', mockAnalyticsSummary);

	await page.route('**/api/logs/analytics/token-usage', async route => {
		await json(route, {
			groups: [
				{
					key: 'resilient',
					inputTokens: 120,
					outputTokens: 220,
					totalTokens: 340,
					requests: 7
				}
			]
		});
	});

	await page.route('**/v1/models', route => json(route, { data: [] }));

	await page.route('**/v1/chat/completions', async route => {
		chatUrls.push(route.request().url());
		chatRequests.push(route.request().postDataJSON() as Record<string, unknown>);
		await json(route, {
			id: 'chatcmpl-test',
			choices: [
				{
					message: {
						role: 'assistant',
						content: 'pong'
					}
				}
			]
		});
	});

	await page.route('**/mcp', async route => {
		const body = route.request().postDataJSON() as { method?: string };
		mcpUrls.push(route.request().url());
		mcpRequests.push(body as Record<string, unknown>);
		mcpHeaders.push(route.request().headers());
		if (body.method === 'initialize') {
			await json(
				route,
				{ jsonrpc: '2.0', id: 1, result: { protocolVersion: '2025-03-26' } },
				{ 'Mcp-Session-Id': 'session-1' }
			);
			return;
		}
		if (body.method === 'tools/list') {
			await json(
				route,
				{
					jsonrpc: '2.0',
					id: 2,
					result: {
						tools: [
							{
								name: 'echo',
								description: 'Echoes back the input string',
								inputSchema: {
									type: 'object',
									properties: {
										text: { type: 'string', description: 'Text to echo' }
									},
									required: ['text']
								}
							}
						]
					}
				},
				{ 'Mcp-Session-Id': 'session-1' }
			);
			return;
		}
		if (body.method === 'tools/call') {
			await json(
				route,
				{
					jsonrpc: '2.0',
					id: 3,
					result: {
						content: [{ type: 'text', text: 'echo result' }]
					}
				},
				{ 'Mcp-Session-Id': 'session-1' }
			);
			return;
		}
		await json(route, { jsonrpc: '2.0', result: {} }, { 'Mcp-Session-Id': 'session-1' });
	});

	return {
		/** Reports hybrid storage in /api/runtime; the config flags still follow the mocked config. */
		useHybridStore() {
			configStoreMode = 'hybrid';
		},
		postedConfigs,
		postedRawConfigs,
		chatRequests,
		chatUrls,
		mcpRequests,
		mcpUrls,
		mcpHeaders
	};
}

export async function json(route: Route, body: unknown, headers: Record<string, string> = {}) {
	await route.fulfill({
		status: 200,
		contentType: 'application/json',
		headers,
		body: JSON.stringify(body)
	});
}

export function configWithClaudeSubscriptionKey(): TestConfig {
	const config = populatedConfig();
	const llm = config.llm as {
		models: Array<Record<string, unknown>>;
		providers?: unknown[];
	};
	llm.models.push({
		name: 'claude-sub',
		provider: 'anthropic',
		params: {
			apiKey: 'sk-ant-oat01-testkey1234567890abcdef'
		}
	});
	return config;
}

function upsertFileConfigResource(
	config: TestConfig,
	kind: string,
	input: unknown,
	previousId?: string
) {
	const value = structuredClone(record(input));
	if (kind === 'modelCatalog') {
		const configSection = ensureRecord(config, 'config');
		const sources = array(configSection.modelCatalog).filter(
			source => record(source).inline === undefined
		);
		if (value.custom !== undefined) sources.push({ inline: value.custom });
		configSection.modelCatalog = sources;
		return;
	}
	if (kind === 'llm.provider')
		return upsertSectionList(config, 'llm', 'providers', value, previousId);
	if (kind === 'llm.model')
		return upsertSectionList(
			config,
			'llm',
			'models',
			value,
			previousId,
			item => stringValue(item.id) || stringValue(item.name)
		);
	if (kind === 'llm.virtualModel')
		return upsertSectionList(config, 'llm', 'virtualModels', value, previousId);
	if (kind === 'mcp.target') return upsertSectionList(config, 'mcp', 'targets', value, previousId);
	if (kind === 'llm.policy' || kind === 'mcp.policy' || kind === 'ui.policy') {
		if (!previousId) throw new Error(`${kind} writes require an id`);
		const sectionName = kind.split('.')[0];
		const section = ensureRecord(config, sectionName);
		const policies = ensureRecord(section, 'policies');
		const policyId = previousId;
		if (kind === 'llm.policy' && policyId === 'apiKey') {
			value.keys = record(policies.apiKey).keys ?? [];
		}
		policies[policyId] = value;
		return;
	}
	if (kind === 'llm.apiKey' || kind === 'identity.apiKey') {
		const keys =
			kind === 'identity.apiKey'
				? ensureArray(config, 'apiKeys')
				: ensureArray(
						ensureRecord(ensureRecord(ensureRecord(config, 'llm'), 'policies'), 'apiKey'),
						'keys'
					);
		const index = previousId
			? keys.findIndex((key, keyIndex) => {
					const keyValue = record(key);
					return (
						(stringValue(record(keyValue.metadata)['agentgateway.dev/id']) ||
							`@index:${keyIndex}`) === previousId
					);
				})
			: -1;
		if (!previousId?.startsWith('@index:')) {
			value.metadata = {
				...record(value.metadata),
				'agentgateway.dev/id': previousId ?? `test-key-${keys.length + 1}`,
				'agentgateway.dev/createdAt': 1783641600
			};
		}
		if (index >= 0) keys[index] = value;
		else keys.push(value);
		return;
	}
	if (kind === 'llm.settings') {
		const llm = ensureRecord(config, 'llm');
		for (const field of llmSettingsFields) {
			if (value[field] === undefined) delete llm[field];
			else llm[field] = value[field];
		}
		return;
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
		if (endpoint && Object.keys(settings).length === 1) {
			mcp.endpoints = array(mcp.endpoints).filter(group => group !== settings);
		}
		return;
	}
	if (kind === 'traffic.gateway') {
		const name = stringValue(value.name);
		if (!name) throw new Error('traffic.gateway writes require a name');
		const gateways = ensureRecord(config, 'gateways');
		if (previousId && previousId !== name) delete gateways[previousId];
		delete value.name;
		gateways[name] = value;
		return;
	}
	if (kind === 'traffic.route' || kind === 'traffic.tcpRoute') {
		const field = kind === 'traffic.route' ? 'routes' : 'tcpRoutes';
		const values = ensureArray(config, field);
		const name = stringValue(value.name);
		if (!name) throw new Error(`${kind} writes require a name`);
		const lookup = previousId ?? name;
		const index = values.findIndex(item => stringValue(record(item).name) === lookup);
		if (index >= 0) values[index] = value;
		else values.push(value);
	}
}

function deleteFileConfigResource(config: TestConfig, kind: string, id: string) {
	if (kind === 'modelCatalog') {
		const configSection = record(config.config);
		configSection.modelCatalog = array(configSection.modelCatalog).filter(
			source => record(source).inline === undefined
		);
		return;
	}
	if (kind === 'llm.provider') return deleteSectionList(config, 'llm', 'providers', id);
	if (kind === 'llm.model')
		return deleteSectionList(
			config,
			'llm',
			'models',
			id,
			item => stringValue(item.id) || stringValue(item.name)
		);
	if (kind === 'llm.virtualModel') return deleteSectionList(config, 'llm', 'virtualModels', id);
	if (kind === 'mcp.target') return deleteSectionList(config, 'mcp', 'targets', id);
	if (kind === 'llm.policy' || kind === 'mcp.policy' || kind === 'ui.policy') {
		delete record(record(config[kind.split('.')[0]]).policies)[id];
		return;
	}
	if (kind === 'llm.apiKey' || kind === 'identity.apiKey') {
		const policy =
			kind === 'identity.apiKey' ? config : record(record(record(config.llm).policies).apiKey);
		const field = kind === 'identity.apiKey' ? 'apiKeys' : 'keys';
		policy[field] = array(policy[field]).filter((key, index) => {
			const value = record(key);
			return (
				(stringValue(record(value.metadata)['agentgateway.dev/id']) || `@index:${index}`) !== id
			);
		});
		return;
	}
	if (kind === 'llm.settings') {
		const llm = record(config.llm);
		for (const field of llmSettingsFields) delete llm[field];
		return;
	}
	if (kind === 'mcp.settings') {
		const mcp = record(config.mcp);
		for (const field of mcpSettingsFields) delete mcp[field];
		return;
	}
	if (kind === 'traffic.gateway') {
		delete record(config.gateways)[id];
		return;
	}
	if (kind === 'traffic.route' || kind === 'traffic.tcpRoute') {
		const field = kind === 'traffic.route' ? 'routes' : 'tcpRoutes';
		config[field] = array(config[field]).filter(item => stringValue(record(item).name) !== id);
	}
}

function upsertSectionList(
	config: TestConfig,
	sectionName: string,
	field: string,
	value: Record<string, unknown>,
	previousId?: string,
	identity: (value: Record<string, unknown>) => string = item => stringValue(item.name)
) {
	const values = ensureArray(ensureRecord(config, sectionName), field);
	const lookup = previousId ?? identity(value);
	const index = values.findIndex(item => identity(record(item)) === lookup);
	if (index >= 0) values[index] = value;
	else values.push(value);
}

function deleteSectionList(
	config: TestConfig,
	sectionName: string,
	field: string,
	id: string,
	identity: (value: Record<string, unknown>) => string = item => stringValue(item.name)
) {
	const section = record(config[sectionName]);
	section[field] = array(section[field]).filter(item => identity(record(item)) !== id);
}

function ensureRecord(parent: Record<string, unknown>, field: string) {
	const existing = record(parent[field]);
	parent[field] = existing;
	return existing;
}

function ensureArray(parent: Record<string, unknown>, field: string) {
	const existing = array(parent[field]);
	parent[field] = existing;
	return existing;
}

function record(value: unknown): Record<string, unknown> {
	return value && typeof value === 'object' && !Array.isArray(value)
		? (value as Record<string, unknown>)
		: {};
}

function array(value: unknown): unknown[] {
	return Array.isArray(value) ? value : [];
}

function stringValue(value: unknown) {
	return typeof value === 'string' ? value : '';
}
