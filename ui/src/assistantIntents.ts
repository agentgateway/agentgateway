// The built-in assistant catalogue: intents, page notes and next-step rules, as data.
import type {
	AssistantContext,
	Block,
	BlockState,
	Catalogue,
	Intent,
	NextRule,
	PageEntry,
	Variant
} from '@/assistant';

// #region Helpers

type Ctx = AssistantContext;

const has = (value: number | null) => value != null && value > 0;
const zero = (value: number | null) => value === 0;

function count(value: number, word: string, plural = `${word}s`) {
	return `${value} ${value === 1 ? word : plural}`;
}

const text = (value: string): Block => ({ type: 'text', text: value });
const steps = (...items: string[]): Block => ({ type: 'steps', items });
const card = (state: BlockState, title: string, body?: string): Block =>
	body ? { type: 'status', state, title, text: body } : { type: 'status', state, title };
const links = (to: string[], docs?: string, docsLabel?: string): Block => ({
	type: 'links',
	to,
	...(docs ? { docs: `documentation/${docs}` } : {}),
	...(docsLabel ? { docsLabel } : {})
});
const checklist = (items: string[]): Block => ({ type: 'checklist', items });
const choices = (intents: string[]): Block => ({ type: 'choices', intents });
const diagram = (name: string): Block => ({ type: 'diagram', name });

/** A variant with no condition. Put it last. */
function always(id: string, blocks: Variant['blocks'], followUps: Variant['followUps']): Variant {
	return { id, blocks, followUps };
}

function variant(
	id: string,
	when: (ctx: Ctx) => boolean,
	blocks: Variant['blocks'],
	followUps: Variant['followUps'],
	edits?: boolean
): Variant {
	return edits ? { id, when, blocks, followUps, edits } : { id, when, blocks, followUps };
}

const llmOff = (blocks: Block[]) =>
	variant(
		'llm-off',
		ctx => !ctx.llm,
		() => [text('Switch on the LLM area first. It takes one click on the next page.'), ...blocks],
		['start'],
		true
	);

const mcpOff = (blocks: Block[]) =>
	variant(
		'mcp-off',
		ctx => !ctx.mcp,
		() => [text('Switch on the MCP area first. It takes one click on the next page.'), ...blocks],
		['start'],
		true
	);

const noModels = (blocks: Block[], followUps: string[] = ['models.add']) =>
	variant(
		'no-models',
		ctx => zero(ctx.models),
		() => [text('Add a model first.'), ...blocks],
		followUps
	);

const greetingLine = (product: string | null) =>
	`Hi. I'm a scripted ${product ? `${product} ` : ''}guide, not an AI. I check your setup and link you to the page you need.`;

const logsOff = card('warn', 'Logs are off.', 'Logs need a database to store requests.');

// #endregion

// #region Getting started

const greeting: Intent = {
	id: 'greeting',
	area: 'meta',
	title: 'Greeting',
	phrases: [],
	internal: true,
	variants: [
		variant(
			'dump',
			ctx => ctx.dump,
			(_, env) => [
				text(greetingLine(env.productName)),
				text(
					'This gateway gets its config from a control plane. You can look around, but not edit here.'
				)
			],
			['page.about', 'concept.overview', 'docs']
		),
		variant(
			'nothing-on',
			ctx => !ctx.llm && !ctx.mcp,
			(_, env) => [
				text(greetingLine(env.productName)),
				text('Nothing is set up yet. What do you want to do first?'),
				choices(['start.llm', 'start.mcp', 'start.traffic'])
			],
			['concept.overview', 'docs']
		),
		variant(
			'no-models',
			ctx => ctx.llm && zero(ctx.models),
			(_, env) => [
				text(greetingLine(env.productName)),
				text('LLM is on, but you have no models yet.'),
				checklist(['model', 'firstRequest', 'key', 'guardrail'])
			],
			['models.add', 'models.about', 'topics']
		),
		variant(
			'mcp-only',
			ctx => ctx.mcp && !ctx.llm,
			(ctx, env) => [
				text(greetingLine(env.productName)),
				text(
					ctx.mcpServers == null
						? 'MCP is on.'
						: `MCP is on. You have ${count(ctx.mcpServers, 'server')}.`
				),
				checklist(['mcpServer', 'mcpPolicy'])
			],
			ctx => [has(ctx.mcpServers) ? 'mcp.try' : 'mcp.add', 'topics']
		),
		always(
			'setup',
			(_, env) => [
				text(greetingLine(env.productName)),
				text("Here's where your setup stands."),
				checklist(env.greetingChecks)
			],
			['status', 'trouble.request', 'topics']
		)
	]
};

const start: Intent = {
	id: 'start',
	area: 'start',
	title: 'Help me get started',
	phrases: [
		'get started',
		'getting started',
		'start',
		'begin',
		'new here',
		'first steps',
		'set up',
		'quickstart',
		'where do i start'
	],
	alias: ctx => (ctx.llm || ctx.mcp ? 'next' : null),
	variants: [
		always(
			'nothing-on',
			() => [
				text('Pick what you want to put behind the gateway.'),
				choices(['start.llm', 'start.mcp', 'start.traffic']),
				links([], 'quickstart/')
			],
			['concept.overview']
		)
	]
};

const startLlm: Intent = {
	id: 'start.llm',
	area: 'models',
	title: 'I want to call AI models',
	phrases: ['call model', 'use llm', 'llm gateway', 'openai', 'anthropic', 'chat with model'],
	variants: [
		llmOff([links(['addModel'], 'quickstart/llm/')]),
		variant(
			'no-models',
			ctx => zero(ctx.models),
			() => [
				text('Three steps get you a working setup.'),
				steps('Add a model.', 'Send it a test message.', 'Create a key for your app.'),
				links(['addModel'], 'quickstart/llm/')
			],
			['models.add', 'playground.try', 'keys.create'],
			true
		),
		variant(
			'has-models',
			ctx => has(ctx.models),
			ctx => [
				text(`You already have ${count(ctx.models ?? 0, 'model')}.`),
				checklist(['model', 'firstRequest', 'key']),
				links(['models'], 'quickstart/llm/')
			],
			['playground.try', 'keys.create', 'models.add']
		),
		always(
			'default',
			() => [
				text('Add a model, send it a test message, then create a key for your app.'),
				links(['addModel'], 'quickstart/llm/')
			],
			['models.add', 'playground.try', 'keys.create']
		)
	]
};

const startMcp: Intent = {
	id: 'start.mcp',
	area: 'mcp',
	title: 'I want to share tools with agents',
	phrases: ['mcp', 'tools', 'tool server', 'agent tools', 'share tools'],
	variants: [
		mcpOff([links(['addMcpServer'], 'quickstart/mcp/')]),
		variant(
			'has-servers',
			ctx => has(ctx.mcpServers),
			ctx => [
				text(`You have ${count(ctx.mcpServers ?? 0, 'MCP server')}.`),
				checklist(['mcpServer', 'mcpPolicy']),
				links(['mcpServers'], 'quickstart/mcp/')
			],
			['mcp.try', 'mcp.policies', 'mcp.connect']
		),
		always(
			'no-servers',
			() => [
				text('Add an MCP server, then try one of its tools.'),
				links(['addMcpServer'], 'quickstart/mcp/')
			],
			['mcp.about', 'mcp.try', 'mcp.policies']
		)
	]
};

const startTraffic: Intent = {
	id: 'start.traffic',
	area: 'traffic',
	title: 'I want to route plain HTTP traffic',
	phrases: ['http traffic', 'proxy', 'reverse proxy', 'tcp', 'non agentic'],
	variants: [
		variant(
			'off',
			ctx => !ctx.traffic,
			() => [
				text('Switch on the Traffic area first. It takes one click on the next page.'),
				links(['trafficStart'], 'quickstart/non-agentic-http/')
			],
			['concept.gateway', 'concept.route']
		),
		always(
			'on',
			ctx => [
				text(
					ctx.gateways != null && ctx.routes != null
						? `Traffic sends HTTP and TCP requests to your own services. You have ${count(ctx.gateways, 'gateway')} and ${count(ctx.routes, 'route')}.`
						: 'Traffic sends HTTP and TCP requests to your own services.'
				),
				links(['routes'], 'quickstart/non-agentic-http/')
			],
			['concept.gateway', 'concept.route']
		)
	]
};

const next: Intent = {
	id: 'next',
	area: 'start',
	title: 'What should I do next?',
	phrases: ['next', 'what now', 'what next', 'what else', 'then what', 'done'],
	// One variant per next-step rule, added by the registry.
	variants: []
};

const status: Intent = {
	id: 'status',
	area: 'start',
	title: 'Show my setup',
	phrases: ['status', 'overview', 'summary', 'what do i have', 'my setup', 'my config', 'counts'],
	variants: [
		always(
			'status',
			(ctx, env) => [
				...(ctx.reloadFailed
					? [
							card(
								'bad',
								'Your last config change was rejected.',
								'The gateway is running the earlier config.'
							)
						]
					: []),
				text("Here's what's on this gateway."),
				{ type: 'stats', items: ['models', 'keys', 'mcpServers', 'routes'] },
				checklist(env.greetingChecks),
				links(['home'])
			],
			['next', 'trouble.request']
		)
	]
};

const conceptOverview: Intent = {
	id: 'concept.overview',
	area: 'start',
	title: 'How does it all fit together?',
	phrases: [
		'how does it work',
		'fit together',
		'architecture',
		'overview of gateway',
		'what is agentgateway',
		'big picture'
	],
	variants: [
		always(
			'overview',
			() => [
				text(
					'Your apps call the gateway. The gateway checks the key, applies your rules, and passes the request to a model or a tool.'
				),
				diagram('llmPath'),
				text('Dimmed steps are not set up yet.'),
				links([], 'about/introduction/')
			],
			['models.about', 'keys.about', 'mcp.about']
		)
	]
};

// #endregion

// #region Models

const modelsAbout: Intent = {
	id: 'models.about',
	area: 'models',
	title: 'What is a model here?',
	phrases: ['what is model', 'model mean', 'model entry'],
	variants: [
		always(
			'about',
			() => [
				text(
					"A model is a name your apps ask for. It points at a provider and holds that provider's API key. Apps call the gateway by model name."
				),
				links(['models'], 'llm/about/')
			],
			['models.add', 'models.providers', 'models.failover']
		)
	]
};

const modelsAdd: Intent = {
	id: 'models.add',
	area: 'models',
	title: 'Add a model',
	phrases: [
		'add model',
		'new model',
		'create model',
		'connect openai',
		'connect anthropic',
		'provider key',
		'add llm'
	],
	pages: ['/llm/models'],
	variants: [
		llmOff([links(['addModel'], 'llm/providers/')]),
		variant(
			'no-models',
			ctx => zero(ctx.models),
			() => [
				text('You have no models yet.'),
				steps(
					'Open Models and choose Add model.',
					'Pick a provider and a model.',
					"Paste the provider's API key and save."
				),
				links(['addModel'], 'llm/providers/')
			],
			['playground.try', 'keys.create', 'models.failover'],
			true
		),
		variant(
			'has-models',
			ctx => has(ctx.models),
			ctx => [
				text(`You have ${count(ctx.models ?? 0, 'model')}. Add another the same way.`),
				links(['addModel'], 'llm/providers/')
			],
			['playground.try', 'keys.create', 'models.failover'],
			true
		),
		{
			...always(
				'default',
				() => [
					text('Open Models and choose Add model. Pick a provider, paste its API key and save.'),
					links(['addModel'], 'llm/providers/')
				],
				['playground.try', 'keys.create', 'models.failover']
			),
			edits: true
		}
	]
};

const modelsProviders: Intent = {
	id: 'models.providers',
	area: 'models',
	title: 'What is a provider?',
	phrases: ['provider', 'shared key', 'reuse api key'],
	pages: ['/llm/providers'],
	variants: [
		always(
			'about',
			ctx => [
				text(
					`A provider is a saved connection to a service like OpenAI. Save it once and several models can share its key.${ctx.providers == null ? '' : ` You have ${count(ctx.providers, 'provider')}.`}`
				),
				links(['providers'], 'llm/providers/')
			],
			['models.add']
		)
	]
};

const modelsFailover: Intent = {
	id: 'models.failover',
	area: 'models',
	title: 'Fall back to another model',
	phrases: [
		'failover',
		'fallback',
		'backup model',
		'virtual model',
		'load balance',
		'split traffic'
	],
	variants: [
		always(
			'about',
			ctx => [
				text(
					'A virtual model is one name that points at several models. Use it to fall back when a provider is down.'
				),
				...(ctx.models != null && ctx.models < 2
					? [text('You need at least two models first.')]
					: []),
				links(['models'], 'llm/virtual-models/')
			],
			['models.add', 'playground.try']
		)
	]
};

const modelsCost: Intent = {
	id: 'models.cost',
	area: 'models',
	title: 'What does a model cost?',
	phrases: ['cost', 'price', 'pricing', 'spend per model', 'token price'],
	pages: ['/llm/costs'],
	variants: [
		always(
			'about',
			() => [
				text(
					'Costs holds the price per token for each model. The gateway uses those prices to work out spend.'
				),
				links(['costs', 'analytics'], 'llm/cost-controls/costs/')
			],
			['analytics.about', 'keys.budget']
		)
	]
};

// #endregion

// #region Playground

const playgroundTry: Intent = {
	id: 'playground.try',
	area: 'playground',
	title: 'Send a test message',
	phrases: ['test', 'try it', 'send message', 'playground', 'chat', 'test model', 'first request'],
	pages: ['/llm/playground'],
	variants: [
		llmOff([links(['playground'])]),
		noModels([links(['addModel'])]),
		variant(
			'strict',
			ctx => ctx.keyMode === 'strict',
			() => [
				text(
					'Open Chat Playground, pick a model, and send a message. Your gateway requires a key, so pick one under Virtual API key too.'
				),
				links(['playground'], 'llm/playground/')
			],
			['logs.see', 'keys.create', 'trouble.request']
		),
		always(
			'default',
			() => [
				text(
					'Open Chat Playground, pick a model, and send a message. The reply comes through your gateway, just like a real app.'
				),
				links(['playground'], 'llm/playground/')
			],
			['logs.see', 'keys.create', 'trouble.request']
		)
	]
};

const playgroundAbout: Intent = {
	id: 'playground.about',
	area: 'playground',
	title: 'What is Chat Playground for?',
	phrases: ['playground for', 'what is playground'],
	variants: [
		always(
			'about',
			() => [
				text(
					'Chat Playground sends real requests through your gateway. Use it to check a model, a key or a guardrail before an app does.'
				),
				links(['playground'])
			],
			['playground.try', 'guardrails.test']
		)
	]
};

// #endregion

// #region Keys

const keysAbout: Intent = {
	id: 'keys.about',
	area: 'keys',
	title: 'What is a virtual API key?',
	phrases: ['what is key', 'virtual key', 'api key mean', 'why key'],
	variants: [
		always(
			'about',
			() => [
				text(
					'A virtual API key is a key you hand to an app or a person. They call the gateway with it. Your real provider keys never leave the gateway.'
				),
				diagram('keyFlow'),
				links(['keys'], 'llm/cost-controls/virtual-keys/')
			],
			['keys.create', 'keys.require', 'keys.budget']
		)
	]
};

const keysCreate: Intent = {
	id: 'keys.create',
	area: 'keys',
	title: 'Create a key',
	phrases: ['create key', 'new key', 'add key', 'make key', 'generate key', 'api key for app'],
	pages: ['/llm/keys'],
	variants: [
		llmOff([links(['keys'])]),
		variant(
			'no-models',
			ctx => zero(ctx.models),
			() => [text('Add a model first, so the key has something to call.'), links(['addModel'])],
			['models.add']
		),
		variant(
			'no-keys',
			ctx => zero(ctx.keys),
			ctx => [
				text(
					has(ctx.models)
						? `You have ${count(ctx.models ?? 0, 'model')} but no keys.`
						: 'You have no keys yet.'
				),
				steps(
					...(ctx.keyMode === null
						? ['Open Virtual API Keys and choose Enable API key auth. Save it.', 'Choose New key.']
						: ['Open Virtual API Keys and choose New key.']),
					'Name it after the app or person.',
					'Copy the key when it shows. You only see it once.'
				),
				links(['keys'], 'llm/cost-controls/virtual-keys/')
			],
			['client.connect', 'keys.require', 'playground.try'],
			true
		),
		variant(
			'has-keys',
			ctx => has(ctx.keys),
			ctx => [
				text(
					`You have ${count(ctx.keys ?? 0, 'key')}. Make one for each app or person, so you can tell them apart in Analytics.`
				),
				links(['keys'], 'llm/cost-controls/virtual-keys/')
			],
			['client.connect', 'keys.require', 'playground.try'],
			true
		),
		{
			...always(
				'default',
				ctx => [
					text(
						ctx.keyMode === null
							? 'Open Virtual API Keys, choose Enable API key auth, and save. Then choose New key and copy the key when it shows.'
							: 'Open Virtual API Keys and choose New key. Copy the key when it shows.'
					),
					links(['keys'], 'llm/cost-controls/virtual-keys/')
				],
				['client.connect', 'keys.require', 'playground.try']
			),
			edits: true
		}
	]
};

const keysRequire: Intent = {
	id: 'keys.require',
	area: 'keys',
	title: 'Require a key on every request',
	phrases: [
		'require key',
		'enforce key',
		'strict',
		'block anonymous',
		'key mode',
		'unauthenticated'
	],
	variants: [
		llmOff([links(['keys'])]),
		variant(
			'strict-no-keys',
			ctx => ctx.keyMode === 'strict' && zero(ctx.keys),
			() => [
				card(
					'warn',
					'Keys are required, but you have none.',
					'Every request gets a 401 until you create a key.'
				),
				text('Open Virtual API Keys to create one.'),
				links(['keys'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'trouble.401'],
			true
		),
		variant(
			'strict',
			ctx => ctx.keyMode === 'strict',
			() => [
				card('ok', 'Keys are required.', 'Requests without a valid key get a 401.'),
				links(['keys'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'trouble.401']
		),
		variant(
			'no-keys',
			ctx => zero(ctx.keys),
			() => [
				text('Create a key first, or every request will be turned away.'),
				links(['keys'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'trouble.401'],
			true
		),
		// The policy can't be read, so say nothing about its state.
		variant(
			'unknown',
			ctx => ctx.keyMode === undefined,
			() => [
				text('Open Virtual API Keys and set Validation mode to Strict.'),
				links(['keys'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'trouble.401'],
			true
		),
		{
			...always(
				'not-strict',
				ctx => [
					card('warn', 'Requests without a key still get through.'),
					text(
						ctx.keyMode === null
							? 'Open Virtual API Keys, choose Enable API key auth, and set Validation mode to Strict.'
							: 'Open Virtual API Keys, choose Settings, and set Validation mode to Strict.'
					),
					links(['keys'], 'configuration/security/authentication/apikey-authn/')
				],
				['keys.create', 'trouble.401']
			),
			edits: true
		}
	]
};

const keysBudget: Intent = {
	id: 'keys.budget',
	area: 'keys',
	title: 'Limit what a key can spend',
	phrases: [
		'budget',
		'spend limit',
		'cap spend',
		'limit key',
		'limit spend',
		'spend per key',
		'quota'
	],
	variants: [
		{
			...always(
				'about',
				() => [
					text(
						'Open a key and add a budget. When the key passes its limit, the gateway blocks it until the window resets.'
					),
					links(['keys'], 'llm/cost-controls/budget-limits/per-key/')
				],
				['analytics.about', 'trouble.429']
			),
			edits: true
		}
	]
};

const keysLost: Intent = {
	id: 'keys.lost',
	area: 'keys',
	title: 'I lost a key',
	phrases: ['lost key', 'forgot key', 'see key again', 'show key', 'rotate key'],
	variants: [
		always(
			'about',
			() => [
				text(
					"A key shows once, when you create it. You can't view it again. Delete the old key and create a new one."
				),
				links(['keys'])
			],
			['keys.create']
		)
	]
};

// #endregion

// #region Client setup

const clientConnect: Intent = {
	id: 'client.connect',
	area: 'client',
	title: 'Connect my app',
	phrases: [
		'connect app',
		'client',
		'sdk',
		'base url',
		'endpoint',
		'curl',
		'python',
		'cursor',
		'ide',
		'point my app',
		'use gateway'
	],
	pages: ['/llm/client-setup'],
	variants: [
		llmOff([links(['clientSetup'])]),
		noModels([links(['addModel'])]),
		always(
			'connect',
			ctx => [
				text(
					ctx.llmUrl
						? `Point your app at \`${ctx.llmUrl}\` in place of the provider's URL. Use a virtual API key in place of the provider key. Client Setup has ready-made snippets for common tools.`
						: "Point your app at the gateway in place of the provider's URL. Use a virtual API key in place of the provider key. Client Setup has ready-made snippets for common tools."
				),
				...(zero(ctx.keys)
					? [text('You have no keys yet. Create one first if you want to tell apps apart.')]
					: []),
				links(['clientSetup', 'keys'], 'quickstart/llm/')
			],
			['keys.create', 'logs.see', 'trouble.request']
		)
	]
};

// #endregion

// #region Guardrails

const guardrailsAbout: Intent = {
	id: 'guardrails.about',
	area: 'guardrails',
	title: 'What are guardrails?',
	phrases: ['guardrail', 'prompt guard', 'what guardrail', 'safety', 'pii'],
	variants: [
		always(
			'about',
			ctx => [
				text(
					'Guardrails check prompts and replies. They can block or mask things like card numbers, emails and phone numbers.'
				),
				ctx.guardrails ? card('ok', 'Guardrails are on.') : card('info', 'No guardrails yet.'),
				links(['guardrails'], 'llm/prompt-guards/overview/')
			],
			['guardrails.add', 'guardrails.test']
		)
	]
};

const guardrailsAdd: Intent = {
	id: 'guardrails.add',
	area: 'guardrails',
	title: 'Block sensitive data',
	phrases: [
		'add guardrail',
		'block pii',
		'mask',
		'credit card',
		'ssn',
		'sensitive data',
		'redact',
		'regex'
	],
	pages: ['/llm/guardrails'],
	variants: [
		llmOff([links(['guardrails'])]),
		noModels([links(['addModel'])]),
		variant(
			'on',
			ctx => ctx.guardrails,
			() => [
				card('ok', 'Guardrails are on.', 'Open the page to change them.'),
				links(['guardrails'], 'llm/prompt-guards/regex/')
			],
			['guardrails.test', 'guardrails.moderation']
		),
		{
			...always(
				'none',
				() => [
					text('You have no guardrails yet.'),
					steps(
						'Open Guardrails and choose Add guard.',
						'Pick Built-in detectors and the data you care about.',
						'Choose Reject request to block it, or Mask matched text to hide the match.'
					),
					links(['guardrails'], 'llm/prompt-guards/regex/')
				],
				['guardrails.test', 'guardrails.moderation']
			),
			edits: true
		}
	]
};

const guardrailsTest: Intent = {
	id: 'guardrails.test',
	area: 'guardrails',
	title: 'Test my guardrails',
	phrases: ['test guardrail', 'check guardrail', 'does guardrail work'],
	alias: ctx => (ctx.guardrails ? null : 'guardrails.add'),
	variants: [
		always(
			'test',
			() => [
				text(
					'Send a made-up card number from Chat Playground. A Reject rule returns an error with your message. A Mask rule hides the number.'
				),
				links(['playground', 'logs'])
			],
			['trouble.blocked', 'logs.see']
		)
	]
};

const guardrailsModeration: Intent = {
	id: 'guardrails.moderation',
	area: 'guardrails',
	title: 'Block harmful content',
	phrases: ['moderation', 'harmful', 'toxic', 'content filter'],
	variants: [
		always(
			'about',
			() => [
				text(
					'A moderation guardrail asks a moderation model to score each prompt, and blocks the ones it flags. Pick OpenAI Moderation when you add a guard.'
				),
				links(['guardrails'], 'llm/prompt-guards/moderation/')
			],
			['guardrails.test']
		)
	]
};

// #endregion

// #region LLM policies

const policiesAbout: Intent = {
	id: 'policies.about',
	area: 'policies',
	title: 'What can LLM policies do?',
	phrases: ['llm policy', 'policies', 'rules for requests'],
	pages: ['/llm/policies'],
	variants: [
		always(
			'about',
			() => [
				text(
					'LLM policies apply to every model request. Use them for rate limits, key checks and browser access.'
				),
				links(['llmPolicies'], 'llm/about/')
			],
			['policies.ratelimit', 'keys.require', 'policies.cors']
		)
	]
};

const policiesRateLimit: Intent = {
	id: 'policies.ratelimit',
	area: 'policies',
	title: 'Limit request rates',
	phrases: ['rate limit', 'throttle', 'too many requests', 'limit requests', 'requests per minute'],
	variants: [
		variant(
			'on',
			ctx => ctx.rateLimit,
			() => [
				card('ok', 'A rate limit is on.', 'Requests over the limit get a 429.'),
				links(['llmPolicies'], 'configuration/resiliency/rate-limits/')
			],
			['trouble.429', 'playground.try']
		),
		{
			...always(
				'off',
				() => [
					text(
						'No rate limit yet. Add one in LLM Policies. Set how many requests to allow, and how often the count refills.'
					),
					links(['llmPolicies'], 'configuration/resiliency/rate-limits/')
				],
				['trouble.429', 'playground.try']
			),
			edits: true
		}
	]
};

const policiesCors: Intent = {
	id: 'policies.cors',
	area: 'policies',
	title: 'Let a browser app call the gateway',
	phrases: ['cors', 'browser', 'cross origin', 'web app', 'origin'],
	variants: [
		variant(
			'blocked',
			ctx => !ctx.llmCors,
			() => [
				card('warn', "This UI's address is not allowed yet."),
				text(
					"Browsers block calls from pages the gateway doesn't list. Add your web app's address to the CORS policy."
				),
				links(['llmPolicies'], 'configuration/security/cors/')
			],
			['trouble.cors'],
			true
		),
		always(
			'allowed',
			() => [
				text(
					"Browsers block calls from pages the gateway doesn't list. Add your web app's address to the CORS policy."
				),
				links(['llmPolicies'], 'configuration/security/cors/')
			],
			['trouble.cors']
		)
	]
};

// #endregion

// #region Logs

const logsSee: Intent = {
	id: 'logs.see',
	area: 'logs',
	title: 'See my requests',
	phrases: ['logs', 'see requests', 'request history', 'what was sent', 'view calls'],
	pages: ['/llm/logs'],
	variants: [
		llmOff([links(['logs'])]),
		variant(
			'off',
			ctx => !ctx.logStore,
			() => [logsOff, links(['rawConfig', 'logs'], 'observability/access-logs/view/')],
			['logs.enable', 'analytics.about', 'trouble.nologs']
		),
		variant(
			'empty',
			ctx => zero(ctx.logCount),
			() => [
				text('Logs are on, but nothing has come through yet. Send a test message.'),
				links(['playground', 'logs'], 'observability/access-logs/view/')
			],
			['playground.try', 'trouble.nologs']
		),
		always(
			'on',
			() => [
				text(
					'Logs lists each model call with its model, tokens and timing. Open one to see the details.'
				),
				links(['logs', 'analytics'], 'observability/access-logs/view/')
			],
			['analytics.about', 'logs.content', 'trouble.nologs']
		)
	]
};

const logsEnable: Intent = {
	id: 'logs.enable',
	area: 'logs',
	title: 'Turn on logs',
	phrases: ['enable logs', 'turn on logs', 'log database', 'store logs', 'logging'],
	variants: [
		variant(
			'on',
			ctx => ctx.logStore,
			() => [card('ok', 'Logs are on.'), links(['logs'], 'observability/access-logs/view/')],
			['logs.see', 'playground.try']
		),
		{
			...always(
				'off',
				() => [
					text(
						'Logs and Analytics need a database. Set `config.logging.database.url` in Raw Configuration, then save. A SQLite file works.'
					),
					links(['rawConfig'], 'observability/access-logs/view/')
				],
				['logs.see', 'playground.try']
			),
			edits: true
		}
	]
};

const logsContent: Intent = {
	id: 'logs.content',
	area: 'logs',
	title: 'Why are prompts missing from logs?',
	phrases: ['prompt missing', 'no prompt', 'message content', 'log body', 'payload'],
	variants: [
		{
			...always(
				'about',
				() => [
					text(
						'Prompt and reply text is not stored unless you turn it on. Open Logs, choose Settings, and switch on Include prompts and completions in logs.'
					),
					links(['logs'], 'llm/observability/')
				],
				['logs.see']
			),
			edits: true
		}
	]
};

const analyticsAbout: Intent = {
	id: 'analytics.about',
	area: 'logs',
	title: 'See usage and spend',
	phrases: ['analytics', 'usage', 'spend', 'dashboard', 'tokens used', 'who is using', 'charts'],
	pages: ['/llm/analytics'],
	alias: ctx => (ctx.llm && !ctx.logStore ? 'logs.see' : null),
	variants: [
		always(
			'on',
			() => [
				text(
					'Analytics charts your model traffic by model, user and provider. It reads the same data as Logs.'
				),
				links(['analytics', 'costs'], 'llm/cost-controls/dashboard/')
			],
			['models.cost', 'keys.budget', 'logs.see']
		)
	]
};

const obsMetrics: Intent = {
	id: 'obs.metrics',
	area: 'logs',
	title: 'Send metrics and traces elsewhere',
	phrases: ['metrics', 'traces', 'tracing', 'prometheus', 'opentelemetry', 'otel'],
	variants: [
		always(
			'about',
			() => [
				text(
					'The gateway exposes metrics, and can send traces and access logs to your own tools. Set up traces under Settings, Observability.'
				),
				links(['settingsObs'], 'observability/metrics/overview/')
			],
			['logs.see']
		)
	]
};

// #endregion

// #region MCP

const mcpAbout: Intent = {
	id: 'mcp.about',
	area: 'mcp',
	title: 'What is MCP?',
	phrases: ['what is mcp', 'mcp mean', 'model context protocol', 'what are tools'],
	variants: [
		always(
			'about',
			() => [
				text(
					'MCP is how AI agents use tools. An MCP server offers the tools. The gateway puts all your servers behind one address and decides who can use what.'
				),
				diagram('mcpPath'),
				links(['mcpServers'], 'mcp/about/')
			],
			['mcp.add', 'mcp.policies', 'mcp.try']
		)
	]
};

const mcpAdd: Intent = {
	id: 'mcp.add',
	area: 'mcp',
	title: 'Add an MCP server',
	phrases: ['add mcp', 'add server', 'new mcp server', 'connect mcp', 'add tool', 'mcp target'],
	pages: ['/mcp/servers'],
	variants: [
		mcpOff([links(['addMcpServer'], 'quickstart/mcp/')]),
		variant(
			'none',
			ctx => zero(ctx.mcpServers),
			() => [
				text('You have no MCP servers yet. Add one, then try its tools.'),
				links(['addMcpServer'], 'quickstart/mcp/')
			],
			['mcp.try', 'mcp.policies', 'mcp.connect'],
			true
		),
		variant(
			'some',
			ctx => has(ctx.mcpServers),
			ctx => [
				text(
					`You have ${count(ctx.mcpServers ?? 0, 'MCP server')}. Agents reach all of them through the gateway.`
				),
				links(['addMcpServer'], 'quickstart/mcp/')
			],
			['mcp.try', 'mcp.policies', 'mcp.connect'],
			true
		),
		{
			...always(
				'default',
				() => [
					text('Open MCP Servers and choose Add server.'),
					links(['addMcpServer'], 'quickstart/mcp/')
				],
				['mcp.try', 'mcp.policies', 'mcp.connect']
			),
			edits: true
		}
	]
};

const mcpPolicies: Intent = {
	id: 'mcp.policies',
	area: 'mcp',
	title: 'Control who can use a tool',
	phrases: [
		'tool policy',
		'mcp policy',
		'tool access',
		'restrict tool',
		'allow tool',
		'hide tool',
		'authorize',
		'policies'
	],
	pages: ['/mcp/policies'],
	variants: [
		mcpOff([links(['mcpPolicies'], 'mcp/mcp-authz/')]),
		variant(
			'no-servers',
			ctx => zero(ctx.mcpServers),
			() => [text('Add an MCP server first.'), links(['addMcpServer'], 'mcp/mcp-authz/')],
			['mcp.add']
		),
		variant(
			'none',
			ctx => zero(ctx.mcpPolicies),
			() => [
				card('warn', 'Any caller can use every tool.'),
				text('Add a rule in MCP Policies to choose which tools a caller can see and run.'),
				links(['mcpPolicies'], 'mcp/mcp-authz/')
			],
			['mcp.try', 'concept.cel'],
			true
		),
		variant(
			'some',
			ctx => has(ctx.mcpPolicies),
			ctx => [
				text(`You have ${count(ctx.mcpPolicies ?? 0, 'tool policy', 'tool policies')}.`),
				links(['mcpPolicies'], 'mcp/mcp-authz/')
			],
			['mcp.try', 'concept.cel']
		),
		always(
			'default',
			() => [
				text('MCP Policies choose which tools a caller can see and run.'),
				links(['mcpPolicies'], 'mcp/mcp-authz/')
			],
			['mcp.try', 'concept.cel']
		)
	]
};

const mcpTry: Intent = {
	id: 'mcp.try',
	area: 'mcp',
	title: 'Call a tool',
	phrases: ['call tool', 'try tool', 'test tool', 'tool playground', 'run tool'],
	pages: ['/mcp/playground'],
	variants: [
		mcpOff([links(['mcpPlayground'])]),
		variant(
			'no-servers',
			ctx => zero(ctx.mcpServers),
			() => [text('Add an MCP server first.'), links(['addMcpServer'])],
			['mcp.add']
		),
		always(
			'try',
			() => [
				text(
					'Open Tool Playground and choose Initialize. Pick a tool, fill in its inputs, and choose Call tool.'
				),
				links(['mcpPlayground'])
			],
			['mcp.policies', 'trouble.mcp']
		)
	]
};

const mcpConnect: Intent = {
	id: 'mcp.connect',
	area: 'mcp',
	title: 'Connect an agent to my tools',
	phrases: ['connect agent', 'mcp client', 'mcp endpoint', 'mcp url', 'agent setup'],
	variants: [
		mcpOff([links(['mcpServers'], 'mcp/connect/')]),
		variant(
			'known',
			ctx => has(ctx.mcpServers) && Boolean(ctx.mcpUrl),
			ctx => [
				text(`Point your agent's MCP settings at \`${ctx.mcpUrl}\`. It sees every tool you allow.`),
				links(['mcpServers'], 'mcp/connect/')
			],
			['mcp.policies', 'mcp.try']
		),
		always(
			'unknown',
			() => [
				text('Add an MCP server first. The gateway then gives you one address for all of them.'),
				links(['addMcpServer'], 'mcp/connect/')
			],
			['mcp.add', 'mcp.try']
		)
	]
};

// #endregion

// #region Traffic and concepts

const trafficAbout: Intent = {
	id: 'traffic.about',
	area: 'traffic',
	title: 'What is the Traffic area for?',
	phrases: ['traffic', 'what is traffic'],
	variants: [
		always(
			'about',
			() => [
				text(
					'Traffic puts any HTTP or TCP service behind the gateway. Most model and tool setups never need it.'
				),
				links(['gateways', 'routes'], 'configuration/overview/')
			],
			['concept.gateway', 'concept.route']
		)
	]
};

const conceptGateway: Intent = {
	id: 'concept.gateway',
	area: 'traffic',
	title: 'What is a gateway?',
	phrases: ['what is gateway', 'gateway mean', 'port', 'listener'],
	pages: ['/traffic/gateways', '/traffic/listeners'],
	variants: [
		always(
			'about',
			ctx => [
				text(
					`A gateway is a door: a port that accepts requests. Routes decide where each request goes next.${ctx.gateways == null ? '' : ` You have ${count(ctx.gateways, 'gateway')}.`}`
				),
				links(['gateways'], 'configuration/gateways/')
			],
			['concept.route', 'concept.backend']
		)
	]
};

const conceptRoute: Intent = {
	id: 'concept.route',
	area: 'traffic',
	title: 'What is a route?',
	phrases: ['what is route', 'route mean', 'path match', 'host match'],
	pages: ['/traffic/routes'],
	variants: [
		always(
			'about',
			ctx => [
				text(
					`A route matches requests by host or path and sends them to a backend.${ctx.routes == null ? '' : ` You have ${count(ctx.routes, 'route')}.`}`
				),
				links(['routes'], 'configuration/routes/')
			],
			['concept.backend', 'concept.policy']
		)
	]
};

const conceptBackend: Intent = {
	id: 'concept.backend',
	area: 'traffic',
	title: 'What is a backend?',
	phrases: ['backend', 'upstream', 'destination'],
	variants: [
		always(
			'about',
			() => [
				text(
					'A backend is where a request ends up: your service, a model provider or an MCP server.'
				),
				links(['routes'], 'configuration/backends/')
			],
			['concept.route']
		)
	]
};

const conceptPolicy: Intent = {
	id: 'concept.policy',
	area: 'traffic',
	title: 'What is a policy?',
	phrases: ['what is policy', 'policy mean'],
	pages: ['/traffic/policies'],
	variants: [
		always(
			'about',
			() => [
				text(
					'A policy is a rule the gateway applies to requests, like a rate limit or a key check.'
				),
				links(['llmPolicies', 'mcpPolicies'], 'configuration/overview/')
			],
			['policies.about', 'mcp.policies']
		)
	]
};

const conceptCel: Intent = {
	id: 'concept.cel',
	area: 'traffic',
	title: 'What is CEL?',
	phrases: ['cel', 'expression', 'expression language'],
	pages: ['/cel'],
	variants: [
		always(
			'about',
			() => [
				text(
					'CEL is a small expression language. Policies use it for rules like "only this user may call this tool". Try expressions in CEL Playground.'
				),
				{ type: 'links', to: ['cel'], docs: 'reference/cel/' }
			],
			['mcp.policies']
		)
	]
};

// #endregion

// #region Settings

const settingsAbout: Intent = {
	id: 'settings.about',
	area: 'settings',
	title: "What's in Settings?",
	phrases: ['settings', 'preferences', 'configure ui'],
	pages: ['/settings'],
	variants: [
		always(
			'about',
			() => [
				text(
					'Settings has two tabs. UI covers how this UI is served and who can open it. Observability covers traces and access logs.'
				),
				links(['settingsUi', 'settingsObs'], 'setup/ui/launch-ui/')
			],
			['settings.signin', 'obs.metrics']
		)
	]
};

const settingsSignin: Intent = {
	id: 'settings.signin',
	area: 'settings',
	title: 'Protect this UI with sign-in',
	phrases: ['sign in', 'login', 'protect ui', 'oidc', 'sso', 'password', 'secure ui'],
	variants: [
		variant(
			'signed-in',
			ctx => Boolean(ctx.user),
			ctx => [
				card('ok', `You're signed in as ${ctx.user}.`),
				links(['settingsUi'], 'configuration/security/authentication/oidc/')
			],
			['settings.about']
		),
		{
			...always(
				'open',
				() => [
					card('warn', 'Anyone who can reach this address can open this UI.'),
					text('Add a sign-in policy under Settings, UI.'),
					links(['settingsUi'], 'configuration/security/authentication/oidc/')
				],
				['settings.about']
			),
			edits: true
		}
	]
};

const settingsReadonly: Intent = {
	id: 'settings.readonly',
	area: 'settings',
	title: "Why can't I edit?",
	phrases: ['cant edit', 'read only', 'disabled', 'locked', 'greyed out', 'save disabled'],
	variants: [
		variant(
			'dump',
			ctx => ctx.dump,
			() => [
				text('This gateway gets its config from a control plane. Change it there.'),
				links([], 'llm/configuration-modes/')
			],
			['page.about']
		),
		variant(
			'read-only',
			ctx => ctx.readOnly,
			() => [
				text('This UI is set to read-only. Change the config file instead.'),
				links(['rawConfig'], 'llm/configuration-modes/')
			],
			['trouble.save']
		),
		always(
			'editable',
			() => [
				text(
					'You can edit here. A locked field is owned by the config file. Change it in the file.'
				),
				links(['rawConfig'], 'llm/configuration-modes/')
			],
			['trouble.save']
		)
	]
};

const rawconfigAbout: Intent = {
	id: 'rawconfig.about',
	area: 'settings',
	title: 'Edit the config as YAML',
	phrases: ['yaml', 'raw config', 'config file', 'edit config', 'json'],
	pages: ['/raw-config'],
	variants: [
		always(
			'about',
			() => [
				text(
					'Raw Configuration shows the whole config as YAML. Everything the pages do ends up there.'
				),
				links(['rawConfig'], 'configuration/overview/')
			],
			['settings.readonly']
		)
	]
};

const settingsTheme: Intent = {
	id: 'settings.theme',
	area: 'settings',
	title: 'Switch between light and dark',
	phrases: ['dark mode', 'light mode', 'theme'],
	variants: [always('about', () => [text('Use the sun or moon button at the top right.')], [])]
};

// #endregion

// #region Troubleshooting

const troubleRequest: Intent = {
	id: 'trouble.request',
	area: 'trouble',
	title: 'My request failed',
	phrases: [
		'request failed',
		'error',
		'not working',
		'broken',
		'fails',
		'doesnt work',
		'bad response'
	],
	variants: [
		always(
			'checks',
			ctx => [
				...(ctx.reloadFailed
					? [
							card(
								'bad',
								'Your last config change was rejected.',
								'The gateway is running the earlier config.'
							)
						]
					: []),
				...(ctx.llm && zero(ctx.models)
					? [card('bad', 'You have no models.', 'Every request fails until you add one.')]
					: []),
				...(ctx.keyMode === 'strict' && zero(ctx.keys)
					? [card('bad', 'Keys are required, but you have none.')]
					: []),
				text('What did you see?'),
				choices([
					'trouble.401',
					'trouble.403',
					'trouble.404',
					'trouble.429',
					'trouble.blocked',
					'trouble.cors',
					'trouble.provider'
				]),
				links(['logs'])
			],
			['logs.see']
		)
	]
};

const trouble401: Intent = {
	id: 'trouble.401',
	area: 'trouble',
	title: 'I get 401 Unauthorized',
	phrases: ['401', 'unauthorized', 'invalid key', 'authentication failed'],
	variants: [
		variant(
			'strict',
			ctx => ctx.keyMode === 'strict',
			() => [
				text(
					'Your gateway requires a virtual API key. Send it as `Authorization: Bearer <key>`. Check the key still exists.'
				),
				text('Logs show which side said no.'),
				links(['keys', 'models', 'logs'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'keys.lost', 'logs.see']
		),
		variant(
			'optional',
			ctx => ctx.keyMode === 'optional',
			() => [
				text(
					'Your gateway checks a key when one is sent. Check the key still exists, or remove it.'
				),
				text('Logs show which side said no.'),
				links(['keys', 'models', 'logs'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'keys.lost', 'logs.see']
		),
		variant(
			'provider',
			ctx => ctx.keyMode === null || ctx.keyMode === 'permissive',
			() => [
				text(
					'Your gateway does not require a key, so the provider turned the request down. Check the provider API key on the model.'
				),
				text('Logs show which side said no.'),
				links(['keys', 'models', 'logs'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'keys.lost', 'logs.see']
		),
		always(
			'unknown',
			() => [
				text(
					'The gateway or the provider turned the request down. Check the virtual key still exists, and the provider API key on the model.'
				),
				text('Logs show which side said no.'),
				links(['keys', 'models', 'logs'], 'configuration/security/authentication/apikey-authn/')
			],
			['keys.create', 'keys.lost', 'logs.see']
		)
	]
};

const trouble403: Intent = {
	id: 'trouble.403',
	area: 'trouble',
	title: 'I get 403 Forbidden',
	phrases: ['403', 'forbidden', 'permission denied', 'access denied'],
	variants: [
		always(
			'about',
			() => [
				text(
					'The gateway turned the request down. A guardrail may have blocked the prompt, the key may not be allowed to use that model, or an authorization rule said no.'
				),
				text(
					"Check your guardrails, the key's Model access and your LLM Policies. Logs show which rule said no."
				),
				links(['guardrails', 'keys', 'llmPolicies', 'logs'], 'llm/prompt-guards/overview/')
			],
			['logs.see', 'trouble.blocked', 'trouble.401']
		)
	]
};

const trouble404: Intent = {
	id: 'trouble.404',
	area: 'trouble',
	title: 'The model was not found',
	phrases: ['404', 'model not found', 'unknown model', 'no such model', 'wrong model'],
	variants: [
		variant(
			'no-models',
			ctx => zero(ctx.models),
			() => [text('You have no models yet.'), links(['addModel'], 'llm/about/')],
			['models.add', 'client.connect']
		),
		always(
			'names',
			ctx => [
				text(
					ctx.modelNames.length
						? `The model name in your request must match a name on the Models page. Yours include ${ctx.modelNames.map(name => `\`${name}\``).join(', ')}.`
						: 'The model name in your request must match a name on the Models page.'
				),
				links(['models'], 'llm/about/')
			],
			['models.add', 'client.connect']
		)
	]
};

const trouble429: Intent = {
	id: 'trouble.429',
	area: 'trouble',
	title: 'I get 429 Too Many Requests',
	phrases: [
		'429',
		'too many requests',
		'rate limited',
		'throttled',
		'quota exceeded',
		'budget exceeded'
	],
	variants: [
		variant(
			'rate-limit',
			ctx => ctx.rateLimit,
			() => [
				card('info', 'A rate limit is on.', 'Wait for it to refill, or raise it in LLM Policies.'),
				links(['llmPolicies', 'keys', 'logs'], 'configuration/resiliency/rate-limits/')
			],
			['keys.budget', 'policies.ratelimit']
		),
		always(
			'other',
			() => [
				text(
					"You have no rate limit, so check two things: a budget on the key, or the provider's own limit. Logs show which one."
				),
				links(['llmPolicies', 'keys', 'logs'], 'configuration/resiliency/rate-limits/')
			],
			['keys.budget', 'policies.ratelimit']
		)
	]
};

const troubleBlocked: Intent = {
	id: 'trouble.blocked',
	area: 'trouble',
	title: 'A guardrail blocked my request',
	phrases: ['blocked', 'rejected', 'guardrail blocked', 'request rejected', 'masked'],
	variants: [
		variant(
			'on',
			ctx => ctx.guardrails,
			() => [
				text(
					'A guardrail matched your prompt or the reply. Open Guardrails to see the rules. Switch a rule to Mask matched text if you want the request to go through.'
				),
				links(['guardrails', 'logs'], 'llm/prompt-guards/overview/')
			],
			['guardrails.test', 'logs.see']
		),
		always(
			'off',
			() => [
				text('You have no guardrails, so something else turned the request down. Check Logs.'),
				links(['logs'], 'llm/prompt-guards/overview/')
			],
			['guardrails.test', 'logs.see']
		)
	]
};

const troubleCors: Intent = {
	id: 'trouble.cors',
	area: 'trouble',
	title: 'Playground says "Failed to fetch"',
	phrases: [
		'failed to fetch',
		'network error',
		'cors error',
		'blocked by cors',
		'playground error'
	],
	variants: [
		variant(
			'blocked',
			ctx => !ctx.llmCors,
			() => [
				card('warn', 'The gateway does not allow calls from this UI yet.'),
				text('Open Chat Playground and choose Apply CORS.'),
				links(['playground', 'llmPolicies'], 'configuration/security/cors/')
			],
			['policies.cors', 'playground.try'],
			true
		),
		always(
			'unreachable',
			ctx => [
				text(
					ctx.llmUrl
						? `The browser could not reach the gateway at \`${ctx.llmUrl}\`. Check the gateway is running and the port is open.`
						: 'The browser could not reach the gateway. Check the gateway is running and the port is open.'
				),
				links(['playground', 'llmPolicies'], 'configuration/security/cors/')
			],
			['policies.cors', 'playground.try']
		)
	]
};

const troubleProvider: Intent = {
	id: 'trouble.provider',
	area: 'trouble',
	title: 'The provider returned an error',
	phrases: ['500', '502', '503', 'provider error', 'upstream error', 'timeout', 'bad gateway'],
	variants: [
		always(
			'about',
			() => [
				text(
					'The gateway reached the provider, and the provider failed. Logs show its status and message. A virtual model can fall back to a second provider.'
				),
				links(['logs', 'models'], 'llm/virtual-models/')
			],
			['models.failover', 'logs.see']
		)
	]
};

const troubleNoLogs: Intent = {
	id: 'trouble.nologs',
	area: 'trouble',
	title: 'No logs are showing',
	phrases: [
		'no logs',
		'no logs showing',
		'logs empty',
		'nothing in logs',
		'missing logs',
		'analytics empty',
		'no data'
	],
	variants: [
		variant(
			'llm-off',
			ctx => !ctx.llm,
			() => [
				text('Logs cover model requests. Switch on the LLM area first.'),
				links(['llmStart'], 'observability/access-logs/view/')
			],
			['start']
		),
		variant(
			'off',
			ctx => !ctx.logStore,
			() => [
				card(
					'warn',
					'Logs are off.',
					'Logs need a database. Set `config.logging.database.url` in Raw Configuration. A SQLite file works.'
				),
				links(['rawConfig'], 'observability/access-logs/view/')
			],
			['logs.enable', 'playground.try']
		),
		variant(
			'empty',
			ctx => zero(ctx.logCount),
			() => [
				text(
					"Logs are on, but no model request has come through yet. Send one from Chat Playground. Tool calls and plain HTTP traffic don't show here."
				),
				links(['playground', 'logs'], 'observability/access-logs/view/')
			],
			['playground.try', 'logs.enable']
		),
		always(
			'has-logs',
			() => [
				text('You have logs. Widen the time range and clear the filters on the Logs page.'),
				links(['logs'], 'observability/access-logs/view/')
			],
			['logs.see', 'playground.try']
		)
	]
};

const troubleSave: Intent = {
	id: 'trouble.save',
	area: 'trouble',
	title: "My change didn't save",
	phrases: ['not saved', 'save failed', 'change not applied', 'config rejected', 'cant save'],
	alias: ctx => (!ctx.reloadFailed && (ctx.readOnly || ctx.dump) ? 'settings.readonly' : null),
	variants: [
		variant(
			'rejected',
			ctx => ctx.reloadFailed,
			() => [
				card(
					'bad',
					'The gateway rejected your last change.',
					'It keeps running the earlier config. Fix the error shown at the top of the page and save again.'
				),
				links(['rawConfig'], 'llm/configuration-modes/')
			],
			['settings.readonly']
		),
		always(
			'slow',
			() => [
				text(
					'The gateway takes about a second to apply a change. If a field is locked, the config file owns it.'
				),
				links(['rawConfig'], 'llm/configuration-modes/')
			],
			['settings.readonly']
		)
	]
};

const troubleMcp: Intent = {
	id: 'trouble.mcp',
	area: 'trouble',
	title: 'My tool call failed',
	phrases: ['tool failed', 'mcp error', 'cant connect mcp', 'tool not found', 'no tools'],
	variants: [
		variant(
			'none',
			ctx => zero(ctx.mcpServers),
			() => [text('You have no MCP servers yet.'), links(['addMcpServer'], 'mcp/connect/')],
			['mcp.add']
		),
		variant(
			'policies',
			ctx => has(ctx.mcpPolicies),
			() => [
				text(
					"Check three things: the server is running, its address is right, and a tool policy isn't hiding the tool from you."
				),
				links(['mcpServers', 'mcpPolicies', 'mcpPlayground'], 'mcp/connect/')
			],
			['mcp.policies', 'mcp.try']
		),
		always(
			'default',
			() => [
				text(
					'Check the server is running and its address is right. Tool Playground shows the error the server returned.'
				),
				links(['mcpServers', 'mcpPlayground'], 'mcp/connect/')
			],
			['mcp.policies', 'mcp.try']
		)
	]
};

// #endregion

// #region Meta

const pageAbout: Intent = {
	id: 'page.about',
	area: 'meta',
	title: 'What does this page do?',
	phrases: ['this page', 'what is this', 'which page', 'what does this do', 'explain page'],
	variants: [
		always(
			'page',
			(ctx, env) => [text(env.page ? env.page.text(ctx) : 'This page has no notes yet.')],
			(_, env) => env.page?.followUps ?? ['topics']
		)
	]
};

const topicIntents: Array<[string, (ctx: Ctx) => boolean]> = [
	['start', ctx => !ctx.dump],
	['models.about', ctx => ctx.llm || ctx.dump],
	['playground.about', ctx => ctx.llm],
	['keys.about', ctx => ctx.llm],
	['client.connect', ctx => ctx.llm],
	['guardrails.about', ctx => ctx.llm],
	['policies.about', ctx => ctx.llm],
	['logs.see', ctx => ctx.llm],
	['mcp.about', ctx => ctx.mcp],
	['traffic.about', ctx => ctx.traffic || ctx.dump],
	['concept.overview', ctx => ctx.dump],
	['settings.about', ctx => !ctx.dump],
	['trouble.request', ctx => !ctx.dump]
];

const topics: Intent = {
	id: 'topics',
	area: 'meta',
	title: 'Browse topics',
	phrases: ['topics', 'help', 'menu', 'what can you do', 'options', 'list'],
	variants: [
		always(
			'topics',
			ctx => [
				text('Pick a topic.'),
				choices(topicIntents.filter(([, on]) => on(ctx)).map(([id]) => id))
			],
			[]
		)
	]
};

const docs: Intent = {
	id: 'docs',
	area: 'meta',
	title: 'Where are the docs?',
	phrases: ['docs', 'documentation', 'manual', 'read more', 'guide'],
	variants: [
		always(
			'docs',
			() => [
				text('The docs cover every setting in depth.'),
				links([], 'quickstart/', 'Open the docs')
			],
			['topics']
		)
	]
};

const feedback: Intent = {
	id: 'feedback',
	area: 'meta',
	title: 'Report a problem with this UI',
	phrases: ['feedback', 'bug', 'report', 'issue', 'complain'],
	variants: [
		always(
			'feedback',
			() => [
				text('Open an issue on GitHub. Say what happened and what you expected.'),
				{ type: 'links', to: [], feedback: true }
			],
			[]
		)
	]
};

const about: Intent = {
	id: 'about',
	area: 'meta',
	title: 'What are you?',
	phrases: ['who are you', 'are you ai', 'are you a bot', 'are you human', 'what are you'],
	variants: [
		always(
			'about',
			() => [
				text(
					"No, I'm not an AI. I'm a fixed list of answers. I match your question to one and check your setup. Nothing you type leaves your browser."
				)
			],
			['topics', 'status']
		)
	]
};

const hello: Intent = {
	id: 'hello',
	area: 'meta',
	title: 'Hello',
	phrases: ['hi', 'hello', 'hey'],
	typedOnly: true,
	alias: () => 'greeting',
	variants: []
};

const thanks: Intent = {
	id: 'thanks',
	area: 'meta',
	title: 'Thanks',
	phrases: ['thanks', 'thank you', 'cheers', 'great'],
	typedOnly: true,
	variants: [always('thanks', () => [text('Any time.')], [])]
};

const fallback: Intent = {
	id: 'fallback',
	area: 'meta',
	title: 'Fallback',
	phrases: [],
	internal: true,
	variants: [
		always(
			'fallback',
			(_, env) => [
				text("I don't have an answer for that yet."),
				...(env.near.length ? [text('These are close:'), choices(env.near)] : []),
				links([], 'quickstart/', 'Search the docs')
			],
			['topics', 'status']
		)
	]
};

const choose: Intent = {
	id: 'choose',
	area: 'meta',
	title: 'Did you mean',
	phrases: [],
	internal: true,
	variants: [
		always('choose', (_, env) => [text('Did you mean one of these?'), choices(env.near)], [
			'topics'
		])
	]
};

// #endregion

// #region Pages

const pages: PageEntry[] = [
	{
		paths: ['/'],
		text: () => "Home shows what's set up and what needs attention.",
		followUps: ['next', 'status']
	},
	{
		paths: ['/llm/models'],
		text: ctx =>
			`Models lists the models your apps can ask for.${ctx.models == null ? '' : ` You have ${count(ctx.models, 'model')}.`}`,
		followUps: ['models.add', 'models.failover', 'playground.try']
	},
	{
		paths: ['/llm/providers'],
		text: () => 'Providers holds saved connections that several models can share.',
		followUps: ['models.providers', 'models.add']
	},
	{
		paths: ['/llm/policies'],
		text: () => 'LLM Policies holds rules for every model request.',
		followUps: ['policies.ratelimit', 'keys.require', 'policies.cors']
	},
	{
		paths: ['/llm/guardrails'],
		text: () => 'Guardrails checks prompts and replies for things you want blocked or hidden.',
		followUps: ['guardrails.add', 'guardrails.test']
	},
	{
		paths: ['/llm/keys'],
		text: ctx =>
			`Virtual API Keys lists the keys your apps and people use.${ctx.keys == null ? '' : ` You have ${count(ctx.keys, 'key')}.`}`,
		followUps: ['keys.create', 'keys.require', 'keys.budget']
	},
	{
		paths: ['/llm/costs'],
		text: () => 'Costs holds what each model charges per token.',
		followUps: ['models.cost', 'analytics.about']
	},
	{
		paths: ['/llm/analytics'],
		text: () => 'Analytics charts your model traffic by model, user and provider.',
		followUps: ['analytics.about', 'trouble.nologs']
	},
	{
		paths: ['/llm/logs'],
		text: () => 'Logs lists recent model calls. Open one to see the request and reply.',
		followUps: ['logs.content', 'trouble.nologs']
	},
	{
		paths: ['/llm/client-setup'],
		text: () => 'Client Setup gives you snippets to point your tools at the gateway.',
		followUps: ['client.connect', 'keys.create']
	},
	{
		paths: ['/llm/playground'],
		text: () => 'Chat Playground sends real requests through your gateway.',
		followUps: ['playground.try', 'guardrails.test', 'trouble.cors']
	},
	{
		paths: ['/llm/get-started', '/mcp/get-started', '/traffic/get-started'],
		text: () => 'This area is off. Switch it on here to see its pages.',
		followUps: ['start']
	},
	{
		paths: ['/mcp/servers'],
		text: ctx =>
			`MCP Servers lists the tool servers behind your gateway.${ctx.mcpServers == null ? '' : ` You have ${count(ctx.mcpServers, 'server')}.`}`,
		followUps: ['mcp.add', 'mcp.try', 'mcp.connect']
	},
	{
		paths: ['/mcp/policies'],
		text: () => 'MCP Policies decides who can see and run each tool.',
		followUps: ['mcp.policies', 'concept.cel']
	},
	{
		paths: ['/mcp/playground'],
		text: () => 'Tool Playground connects to your gateway and runs a tool.',
		followUps: ['mcp.try', 'trouble.mcp']
	},
	{
		paths: ['/traffic/gateways'],
		text: () => 'Gateways lists the ports that accept requests.',
		followUps: ['concept.gateway', 'concept.route']
	},
	{
		paths: ['/traffic/listeners'],
		text: () => 'Listeners shows each port and the protocol it speaks.',
		followUps: ['concept.gateway']
	},
	{
		paths: ['/traffic/routes'],
		text: () => 'Routes decides where each request goes.',
		followUps: ['concept.route', 'concept.backend']
	},
	{
		paths: ['/traffic/policies'],
		text: () => 'Policies lists the rules attached to your traffic.',
		followUps: ['concept.policy']
	},
	{
		paths: ['/cel'],
		text: () => 'CEL Playground lets you try a rule expression against a sample request.',
		followUps: ['concept.cel']
	},
	{
		paths: ['/raw-config'],
		text: () => 'Raw Configuration shows the whole config as YAML.',
		followUps: ['rawconfig.about', 'settings.readonly']
	},
	{
		paths: ['/settings'],
		text: () => 'Settings covers how this UI is served, and where traces and access logs go.',
		followUps: ['settings.about', 'settings.signin']
	}
];

// #endregion

// #region Next steps

const nextSteps: NextRule[] = [
	{
		when: ctx => ctx.dump,
		intent: 'page.about',
		blocks: () => [
			text('This gateway gets its config from a control plane. Use the pages to look around.')
		]
	},
	{
		when: ctx => ctx.reloadFailed,
		intent: 'trouble.save',
		edits: true,
		blocks: () => [
			card(
				'bad',
				'Your last config change was rejected.',
				'The gateway is running the earlier config.'
			),
			links(['rawConfig'])
		]
	},
	{
		when: ctx => !ctx.llm && !ctx.mcp,
		intent: 'start',
		edits: true,
		blocks: () => [
			text('Nothing is set up yet. Pick an area to switch on.'),
			choices(['start.llm', 'start.mcp', 'start.traffic'])
		]
	},
	{
		when: ctx => ctx.llm && zero(ctx.models),
		intent: 'models.add',
		edits: true,
		blocks: () => [
			text('You have no models yet. Add one to send your first request.'),
			links(['addModel'])
		]
	},
	{
		when: ctx => has(ctx.models) && ctx.logStore && zero(ctx.logCount),
		intent: 'playground.try',
		blocks: ctx => [
			text(`You have ${count(ctx.models ?? 0, 'model')}. Send a test message to see one work.`),
			links(['playground'])
		]
	},
	{
		when: ctx => has(ctx.models) && zero(ctx.keys),
		intent: 'keys.create',
		edits: true,
		blocks: ctx => [
			text(
				`You have ${count(ctx.models ?? 0, 'model')} but no keys. Create a key before you connect an app.`
			),
			links(['keys'])
		]
	},
	{
		when: ctx => has(ctx.keys) && ctx.keyMode !== undefined && ctx.keyMode !== 'strict',
		intent: 'keys.require',
		edits: true,
		blocks: ctx => [
			text(
				`You have ${count(ctx.keys ?? 0, 'key')}, but requests without a key still get through.`
			),
			links(['keys'])
		]
	},
	{
		// Only when logs are on and empty: with logs off, it would hide every rule below.
		when: ctx => has(ctx.keys) && zero(ctx.logCount),
		intent: 'client.connect',
		blocks: () => [text('Your key is ready. Connect your app.'), links(['clientSetup'])]
	},
	{
		when: ctx => has(ctx.models) && !ctx.guardrails,
		intent: 'guardrails.add',
		edits: true,
		blocks: () => [text('Nothing checks your prompts yet. Add a guardrail.'), links(['guardrails'])]
	},
	{
		when: ctx => ctx.llm && !ctx.logStore,
		intent: 'logs.enable',
		edits: true,
		blocks: () => [text("Logs are off, so you can't see your requests yet."), links(['rawConfig'])]
	},
	{
		when: ctx => ctx.mcp && zero(ctx.mcpServers),
		intent: 'mcp.add',
		edits: true,
		blocks: () => [text('MCP is on, but you have no servers.'), links(['addMcpServer'])]
	},
	{
		when: ctx => has(ctx.mcpServers) && zero(ctx.mcpPolicies),
		intent: 'mcp.policies',
		edits: true,
		blocks: () => [
			text('Any caller can use every tool. Add a tool policy.'),
			links(['mcpPolicies'])
		]
	},
	{
		when: () => true,
		intent: 'status',
		blocks: () => [
			text("You've covered the basics."),
			{ type: 'stats', items: ['models', 'keys', 'mcpServers', 'routes'] }
		]
	}
];

// #endregion

// Shown in control plane mode, where the UI only reads.
const dumpIntents = new Set([
	'next',
	'status',
	'concept.overview',
	'models.about',
	'traffic.about',
	'concept.gateway',
	'concept.route',
	'concept.backend',
	'concept.policy',
	'concept.cel',
	'settings.readonly',
	'settings.theme',
	'page.about',
	'topics',
	'docs',
	'feedback',
	'about',
	'hello',
	'thanks'
]);

function hideInDump(intent: Intent): Intent {
	if (intent.internal || dumpIntents.has(intent.id)) return intent;
	const when = intent.when;
	return { ...intent, when: ctx => !ctx.dump && (!when || when(ctx)) };
}

export const assistantCatalogue: Catalogue = {
	intents: [
		greeting,
		start,
		startLlm,
		startMcp,
		startTraffic,
		next,
		status,
		conceptOverview,
		modelsAbout,
		modelsAdd,
		modelsProviders,
		modelsFailover,
		modelsCost,
		playgroundTry,
		playgroundAbout,
		keysAbout,
		keysCreate,
		keysRequire,
		keysBudget,
		keysLost,
		clientConnect,
		guardrailsAbout,
		guardrailsAdd,
		guardrailsTest,
		guardrailsModeration,
		policiesAbout,
		policiesRateLimit,
		policiesCors,
		logsSee,
		logsEnable,
		logsContent,
		analyticsAbout,
		obsMetrics,
		mcpAbout,
		mcpAdd,
		mcpPolicies,
		mcpTry,
		mcpConnect,
		trafficAbout,
		conceptGateway,
		conceptRoute,
		conceptBackend,
		conceptPolicy,
		conceptCel,
		settingsAbout,
		settingsSignin,
		settingsReadonly,
		rawconfigAbout,
		settingsTheme,
		troubleRequest,
		trouble401,
		trouble403,
		trouble404,
		trouble429,
		troubleBlocked,
		troubleCors,
		troubleProvider,
		troubleNoLogs,
		troubleSave,
		troubleMcp,
		pageAbout,
		topics,
		docs,
		feedback,
		about,
		hello,
		thanks,
		fallback,
		choose
	].map(hideInDump),
	pages,
	nextSteps,
	greetingChecks: ctx => {
		if (!ctx.llm && !ctx.mcp) return ['llmOn', 'mcpOn'];
		return [
			...(ctx.llm ? ['model', 'key', 'keyRequired', 'guardrail', 'logs'] : []),
			...(ctx.mcp ? ['mcpServer', 'mcpPolicy'] : [])
		];
	}
};
