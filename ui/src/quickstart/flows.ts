import {
	Bot,
	Cable,
	KeyRound,
	type LucideIcon,
	Network,
	PartyPopper,
	Play,
	Route,
	ScrollText,
	Server,
	Shield,
	ShieldCheck,
	Timer
} from 'lucide-react';

import type { ConfigResourceKind } from '@/api/configResourcesApi';
import { type FlowId, flowSteps, type QuickstartState, type StepId } from '@/quickstart/state';

export const docsBase = 'https://agentgateway.dev/docs/standalone/latest/';
export const docsUrl = (path: string) => `${docsBase}${path}`;

export const mockPort = 4100;
export const mockModelName = 'mock-chat';
export const providerModelName = 'quickstart-chat';
export const demoKeyName = 'alice';

type Flow = { title: string; description: string; icon: LucideIcon; docs: string[] };

export const flows: Record<FlowId, Flow> = {
	llm: {
		title: 'Build an LLM gateway',
		description: 'Add a model, send a request, and see it in the logs.',
		icon: Bot,
		docs: ['documentation/quickstart/llm/', 'documentation/llm/about/']
	},
	secure: {
		title: 'Secure and control',
		description: 'Add guardrails, virtual API keys, and a rate limit.',
		icon: Shield,
		docs: [
			'documentation/llm/prompt-guards/',
			'documentation/configuration/security/authentication/apikey-authn/',
			'documentation/configuration/resiliency/rate-limits/'
		]
	},
	mcp: {
		title: 'MCP gateway',
		description: 'Put MCP servers behind one endpoint, guard the tools with CEL, and call one.',
		icon: Server,
		docs: ['documentation/quickstart/mcp/', 'integrations/mcp/servers/virtual/']
	}
};

type Step = {
	title: string;
	help: string;
	icon: LucideIcon;
	advanced?: { to: string; label: string };
	docs?: string;
	/** Shown under a disabled Next. */
	requirement?: string;
};

export const steps: Record<StepId, Step> = {
	model: {
		title: 'Connect a model',
		help: 'Pick where requests go.',
		icon: Bot,
		advanced: { to: '/llm/models', label: 'Models' },
		docs: 'documentation/llm/about/',
		requirement: 'Create the model to continue.'
	},
	chat: {
		title: 'Send a request',
		help: 'Chat with your model through the gateway.',
		icon: Play,
		advanced: { to: '/llm/playground', label: 'Chat Playground' },
		docs: 'documentation/quickstart/llm/',
		requirement: 'Send a request to continue.'
	},
	keys: {
		title: 'Require API keys',
		help: 'Give each client its own key.',
		icon: KeyRound,
		advanced: { to: '/llm/keys', label: 'Virtual API Keys' },
		docs: 'documentation/configuration/security/authentication/apikey-authn/',
		requirement: 'Send a request with the key.'
	},
	client: {
		title: 'Connect a client',
		help: 'Point any OpenAI client at the gateway.',
		icon: Cable,
		advanced: { to: '/llm/client-setup', label: 'Client Setup' },
		docs: 'documentation/quickstart/llm/'
	},
	logs: {
		title: 'See the traffic',
		help: 'Every request is logged with its model, tokens, and latency.',
		icon: ScrollText,
		advanced: { to: '/llm/logs', label: 'Logs' },
		docs: 'documentation/observability/access-logs/view/'
	},
	guardrails: {
		title: 'Add guardrails',
		help: 'Block or mask sensitive data before it reaches the model.',
		icon: Shield,
		advanced: { to: '/llm/guardrails', label: 'Guardrails' },
		docs: 'documentation/llm/prompt-guards/regex/',
		requirement: 'Send a request that the guardrails catch.'
	},
	'rate-limit': {
		title: 'Limit requests',
		help: 'Cap how many requests the gateway accepts.',
		icon: Timer,
		advanced: { to: '/llm/policies', label: 'Policies' },
		docs: 'documentation/configuration/resiliency/rate-limits/',
		requirement: 'Send 5 requests to hit the limit.'
	},
	server: {
		title: 'Connect an MCP server',
		help: 'Add a server and the gateway serves its tools.',
		icon: Server,
		advanced: { to: '/mcp/servers', label: 'Servers' },
		docs: 'documentation/quickstart/mcp/',
		requirement: 'Connect a server to continue.'
	},
	'tools-policy': {
		title: 'Guard the tools',
		help: 'Use a CEL rule to choose which tools clients can see.',
		icon: ShieldCheck,
		advanced: { to: '/mcp/policies', label: 'Policies' },
		docs: 'documentation/quickstart/mcp/',
		requirement: 'Create the rule to continue.'
	},
	call: {
		title: 'Call a tool',
		help: 'Run a tool through the gateway.',
		icon: Play,
		advanced: { to: '/mcp/playground', label: 'Tool Playground' },
		docs: 'documentation/quickstart/mcp/',
		requirement: 'Call a tool to continue.'
	},
	summary: { title: 'Summary', help: 'Here is what you created.', icon: PartyPopper }
};

// region Presets

export type PresetId =
	| 'mockGateway'
	| 'mockRoute'
	| 'mockModel'
	| 'providerModel'
	| 'llmCors'
	| 'guardrails'
	| 'apiKeyPolicy'
	| 'demoKey'
	| 'rateLimit'
	| 'toolsRoute'
	| 'demoTarget'
	| 'ownTarget'
	| 'mcpCors'
	| 'mcpAuthz';

export type Preset = {
	id: PresetId;
	kind: ConfigResourceKind;
	/** Policy id, or the resource name the preset writes. */
	name: string;
	title: string;
	icon: LucideIcon;
	page: string;
	summary: string;
	/** A policy written by id; the rest are written as new resources. */
	policy?: boolean;
};

const mockReplyCel = `json(request.body).with(b, toJson({
  "id": "chatcmpl-" + uuid(), "object": "chat.completion", "created": 0, "model": b.model,
  "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant",
    "content": "Mock reply. You said: " + b.messages[size(b.messages)-1].content}}],
  "usage": {"prompt_tokens": 12, "completion_tokens": 9, "total_tokens": 21}
}))`;

const toolsCel = `request.path == "/tools/time" ? toJson({"time": string(request.startTime)})
  : request.method == "POST" ? json(request.body).with(b, toJson({"message": b.message}))
  : toJson({"deleted": request.path.split("/")[3]})`;

const demoToolsSchema = {
	openapi: '3.0.0',
	info: { title: 'Quickstart tools', version: '1.0.0' },
	paths: {
		'/tools/time': {
			get: {
				operationId: 'get_time',
				description: 'Returns the current time.',
				responses: { '200': { description: 'ok' } }
			}
		},
		'/tools/echo': {
			post: {
				operationId: 'echo',
				description: 'Echoes back the message.',
				requestBody: {
					required: true,
					content: {
						'application/json': {
							schema: {
								type: 'object',
								properties: { message: { type: 'string' } },
								required: ['message']
							}
						}
					}
				},
				responses: { '200': { description: 'ok' } }
			}
		},
		'/tools/notes/{id}': {
			delete: {
				operationId: 'delete_note',
				description: 'Deletes a note by id.',
				parameters: [{ name: 'id', in: 'path', required: true, schema: { type: 'string' } }],
				responses: { '200': { description: 'ok' } }
			}
		}
	}
};

export const providerChoices = [
	{
		value: 'openAI',
		label: 'OpenAI',
		icon: 'openai',
		model: 'gpt-4o-mini',
		env: '$OPENAI_API_KEY'
	},
	{
		value: 'anthropic',
		label: 'Anthropic',
		icon: 'anthropic',
		model: 'claude-haiku-4-5',
		env: '$ANTHROPIC_API_KEY'
	},
	{
		value: 'gemini',
		label: 'Gemini',
		icon: 'gemini',
		model: 'gemini-2.5-flash',
		env: '$GEMINI_API_KEY'
	}
] as const;

export const presets: Record<PresetId, Preset> = {
	mockGateway: {
		id: 'mockGateway',
		kind: 'traffic.gateway',
		name: 'quickstart-mock',
		title: 'Mock gateway',
		icon: Network,
		page: '/traffic/gateways',
		summary: `Listens on port ${mockPort}`
	},
	mockRoute: {
		id: 'mockRoute',
		kind: 'traffic.route',
		name: 'quickstart-mock-llm',
		title: 'Mock model route',
		icon: Route,
		page: '/traffic/routes',
		summary: 'Answers chat requests with an echo'
	},
	mockModel: {
		id: 'mockModel',
		kind: 'llm.model',
		name: mockModelName,
		title: 'Model',
		icon: Bot,
		page: '/llm/models',
		summary: `${mockModelName} on the mock gateway`
	},
	providerModel: {
		id: 'providerModel',
		kind: 'llm.model',
		name: providerModelName,
		title: 'Model',
		icon: Bot,
		page: '/llm/models',
		summary: 'Your provider'
	},
	llmCors: {
		id: 'llmCors',
		kind: 'llm.policy',
		name: 'cors',
		title: 'Playground access',
		icon: Cable,
		page: '/llm/policies',
		summary: 'Lets this page call the LLM listener',
		policy: true
	},
	guardrails: {
		id: 'guardrails',
		kind: 'llm.policy',
		name: 'guardrails',
		title: 'Guardrails',
		icon: Shield,
		page: '/llm/guardrails',
		summary: 'Reject SSNs and cards, mask emails and phones',
		policy: true
	},
	apiKeyPolicy: {
		id: 'apiKeyPolicy',
		kind: 'llm.policy',
		name: 'apiKey',
		title: 'API key auth',
		icon: KeyRound,
		page: '/llm/keys',
		summary: 'Strict mode',
		policy: true
	},
	demoKey: {
		id: 'demoKey',
		kind: 'llm.apiKey',
		name: demoKeyName,
		title: `Virtual key ${demoKeyName}`,
		icon: KeyRound,
		page: '/llm/keys',
		summary: `A key for the user ${demoKeyName}`
	},
	rateLimit: {
		id: 'rateLimit',
		kind: 'llm.policy',
		name: 'localRateLimit',
		title: 'Local rate limit',
		icon: Timer,
		page: '/llm/policies',
		summary: '3 requests per minute',
		policy: true
	},
	toolsRoute: {
		id: 'toolsRoute',
		kind: 'traffic.route',
		name: 'quickstart-mock-tools',
		title: 'Demo tools route',
		icon: Route,
		page: '/traffic/routes',
		summary: 'Serves get_time, echo, and delete_note'
	},
	demoTarget: {
		id: 'demoTarget',
		kind: 'mcp.target',
		name: 'quickstart-tools',
		title: 'MCP server',
		icon: Server,
		page: '/mcp/servers',
		summary: 'OpenAPI tools on the mock gateway'
	},
	ownTarget: {
		id: 'ownTarget',
		kind: 'mcp.target',
		name: 'quickstart-server',
		title: 'MCP server',
		icon: Server,
		page: '/mcp/servers',
		summary: 'Your MCP server'
	},
	mcpCors: {
		id: 'mcpCors',
		kind: 'mcp.policy',
		name: 'cors',
		title: 'Playground access',
		icon: Cable,
		page: '/mcp/policies',
		summary: 'Lets this page call the MCP listener',
		policy: true
	},
	mcpAuthz: {
		id: 'mcpAuthz',
		kind: 'mcp.policy',
		name: 'mcpAuthorization',
		title: 'MCP authorization',
		icon: ShieldCheck,
		page: '/mcp/policies',
		summary: 'Hide delete_note from clients',
		policy: true
	}
};

/** Inputs a preset value depends on. */
export type PresetContext = {
	state: QuickstartState;
	providerKey: string;
	mockPort: number;
	/** The live value of a policy the preset merges into. */
	existing?: unknown;
};

export function presetValue(id: PresetId, ctx: PresetContext): unknown {
	const { upstream } = ctx.state;
	switch (id) {
		case 'mockGateway':
			return { name: presets.mockGateway.name, port: ctx.mockPort };
		case 'mockRoute':
			return {
				name: presets.mockRoute.name,
				gateways: presets.mockGateway.name,
				matches: [{ path: { pathPrefix: '/v1' } }],
				policies: {
					directResponse: {
						status: 200,
						headers: { 'content-type': '"application/json"' },
						bodyExpression: mockReplyCel
					}
				}
			};
		case 'mockModel':
			return {
				name: mockModelName,
				provider: 'openAI',
				params: {
					model: mockModelName,
					apiKey: 'unused',
					baseUrl: `http://127.0.0.1:${ctx.mockPort}/v1`
				}
			};
		case 'providerModel': {
			const choice =
				providerChoices.find(item => item.value === upstream.provider) ?? providerChoices[0];
			return {
				name: providerModelName,
				provider: choice.value,
				params: { model: upstream.model || choice.model, apiKey: ctx.providerKey || choice.env }
			};
		}
		case 'guardrails':
			return {
				request: [
					{ regex: { action: 'reject', rules: [{ builtin: 'ssn' }, { builtin: 'creditCard' }] } },
					{ regex: { action: 'mask', rules: [{ builtin: 'email' }, { builtin: 'phoneNumber' }] } }
				],
				response: []
			};
		case 'apiKeyPolicy': {
			const { keys: _keys, ...existing } = (ctx.existing ?? {}) as Record<string, unknown>;
			return { ...existing, mode: 'strict' };
		}
		case 'demoKey':
			return {
				key: ctx.state.demoKey ?? '',
				metadata: { name: demoKeyName, user: demoKeyName }
			};
		case 'rateLimit':
			return [{ type: 'requests', maxTokens: 3, tokensPerFill: 3, fillInterval: '60s' }];
		case 'toolsRoute':
			return {
				name: presets.toolsRoute.name,
				gateways: presets.mockGateway.name,
				matches: [{ path: { pathPrefix: '/tools' } }],
				policies: {
					directResponse: {
						status: 200,
						headers: { 'content-type': '"application/json"' },
						bodyExpression: toolsCel
					}
				}
			};
		case 'demoTarget':
			return {
				name: presets.demoTarget.name,
				openapi: { host: `127.0.0.1:${ctx.mockPort}`, schema: JSON.stringify(demoToolsSchema) }
			};
		case 'ownTarget':
			return {
				name: presets.ownTarget.name,
				mcp: { host: upstream.mcpUrl || 'http://localhost:3001/mcp' }
			};
		case 'mcpAuthz':
			return { rules: [upstream.mcp === 'own' ? 'true' : 'mcp.tool.name != "delete_note"'] };
		case 'llmCors':
		case 'mcpCors':
			return ctx.existing;
	}
}

/** Snapshot of the written value, without secrets, so storage never holds a provider key. */
export function snapshotValue(id: PresetId, value: unknown): unknown {
	if (id === 'providerModel') {
		const model = value as { params?: Record<string, unknown> };
		const { apiKey: _apiKey, ...params } = model.params ?? {};
		return { ...model, params };
	}
	if (id === 'demoKey') {
		const { key: _key, ...rest } = value as Record<string, unknown>;
		return rest;
	}
	return value;
}

/** The rows each step shows, in create order. */
export function stepPresets(step: StepId, state: QuickstartState): PresetId[] {
	switch (step) {
		case 'model':
			return state.upstream.llm === 'provider'
				? ['providerModel', 'llmCors']
				: ['mockGateway', 'mockRoute', 'mockModel', 'llmCors'];
		case 'guardrails':
			return ['guardrails'];
		case 'keys':
			return ['apiKeyPolicy', 'demoKey'];
		case 'rate-limit':
			return ['rateLimit'];
		case 'server':
			return state.upstream.mcp === 'own'
				? ['ownTarget', 'mcpCors']
				: ['mockGateway', 'toolsRoute', 'demoTarget', 'mcpCors'];
		case 'tools-policy':
			return ['mcpAuthz'];
		default:
			return [];
	}
}

export function flowPresets(flow: FlowId, state: QuickstartState): PresetId[] {
	const ids = new Set<PresetId>();
	for (const step of flowSteps[flow]) {
		for (const id of stepPresets(step, state)) ids.add(id);
	}
	// Both upstream choices may have been created; the summary lists whichever exist.
	if (flow !== 'mcp') ids.add('providerModel').add('mockModel');
	return [...ids];
}
