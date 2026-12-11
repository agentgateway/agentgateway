// Counts from the live config that tell which goal steps are done; unset when the kind is hidden.
export type FlowConfig = {
	models?: number;
	// Models with their own policies, such as overrides or authorization.
	modelPolicies?: number;
	apiKeys?: number;
	// Keys tagged with metadata of the user's own, such as a team.
	taggedKeys?: number;
	budgetKeys?: number;
	// Keys limited to some models.
	modelLimitedKeys?: number;
	llmPolicies?: string[];
	mcpServers?: number;
	// Authorization and tool access policies only.
	mcpPolicies?: number;
	routes?: number;
	// Frontend policies, such as tracing and access logs.
	frontendPolicies?: string[];
	// Whether `config.database` is set; budgets need it.
	database?: boolean;
};

export type FlowStep = {
	to: string;
	label: string;
	hash?: string;
	search?: Record<string, string>;
	// What to do on the page when the step opens no form of its own.
	hint?: string;
	// Without a check, or when it returns undefined, the step is done once visited during the goal.
	done?: (config: FlowConfig) => boolean | undefined;
};

const some = (count: number | undefined) => (count === undefined ? undefined : count > 0);

export type FlowStage = 'setup' | 'teams' | 'day2';

export const flowStages: Array<{ id: FlowStage; title: string }> = [
	{ id: 'setup', title: 'Set up' },
	{ id: 'teams', title: 'Teams and users' },
	{ id: 'day2', title: 'Day 2' }
];

export type Flow = {
	id: string;
	title: string;
	description: string;
	stage: FlowStage;
	// The area a goal turns on before it opens; unset when it needs none.
	surface?: 'llm' | 'mcp' | 'traffic';
	steps: FlowStep[];
	// Hidden without `config.database`, which key budgets need.
	needsDatabase?: boolean;
};

const playground = { to: '/llm/playground', label: 'LLM Playground' };
const logs = { to: '/llm/logs', label: 'Logs' };

export const flows: Flow[] = [
	{
		id: 'model',
		title: 'Connect a model',
		description: 'Add a model, then try it in the Playground.',
		stage: 'setup',
		surface: 'llm',
		steps: [
			{ to: '/llm/models', hash: 'add=model', label: 'Models', done: c => some(c.models) },
			playground,
			logs
		]
	},
	{
		id: 'secure',
		title: 'Set default policies',
		description: 'Set guardrails, API keys and a rate limit that apply to all models.',
		stage: 'setup',
		surface: 'llm',
		steps: [
			{
				to: '/llm/guardrails',
				search: { guard: 'request:new' },
				label: 'Guardrails',
				done: c => c.llmPolicies?.includes('guardrails')
			},
			{
				to: '/llm/keys',
				search: { key: 'new' },
				label: 'Virtual API Keys',
				done: c => some(c.apiKeys)
			},
			{
				to: '/llm/policies',
				hash: 'localRateLimit',
				label: 'Rate limit',
				done: c => c.llmPolicies?.includes('localRateLimit')
			},
			playground
		]
	},
	{
		id: 'identity',
		title: 'Add an identity provider',
		description: 'Validate JWTs from your IdP and authorize by claim.',
		stage: 'setup',
		surface: 'llm',
		steps: [
			{
				to: '/llm/policies',
				hash: 'jwtAuth',
				label: 'JWT auth',
				done: c => c.llmPolicies?.includes('jwtAuth')
			},
			{
				to: '/llm/policies',
				hash: 'authorization',
				label: 'Authorization',
				done: c => c.llmPolicies?.includes('authorization')
			}
		]
	},
	{
		id: 'mcp',
		title: 'Connect MCP tools',
		description: 'Connect a server and call its tools.',
		stage: 'setup',
		surface: 'mcp',
		steps: [
			{
				to: '/mcp/servers',
				search: { server: 'new' },
				label: 'MCP Servers',
				done: c => some(c.mcpServers)
			},
			{
				to: '/mcp/policies',
				hash: 'mcpAuthorization',
				label: 'MCP Policies',
				done: c => some(c.mcpPolicies)
			},
			{ to: '/mcp/playground', label: 'MCP Playground' }
		]
	},
	{
		id: 'traffic',
		title: 'Route traffic',
		description: 'Send HTTP traffic to your backends.',
		stage: 'setup',
		surface: 'traffic',
		steps: [
			{ to: '/traffic/routes', label: 'Routes', hint: 'Add a route.', done: c => some(c.routes) }
		]
	},
	{
		id: 'users',
		title: 'Onboard users',
		description: 'Issue a key to each user or app.',
		stage: 'teams',
		surface: 'llm',
		steps: [
			{
				to: '/llm/keys',
				search: { key: 'new' },
				label: 'Virtual API Keys',
				done: c => some(c.apiKeys)
			},
			{ to: '/llm/client-setup', label: 'Client Setup' }
		]
	},
	{
		id: 'teams',
		needsDatabase: true,
		title: 'Manage team budgets and models',
		description: 'Tag keys with a team, then set budgets and allowed models.',
		stage: 'teams',
		surface: 'llm',
		steps: [
			{
				to: '/llm/keys',
				search: { key: 'new' },
				label: 'Team tag',
				hint: 'Add a team in Metadata.',
				done: c => some(c.taggedKeys)
			},
			{
				to: '/llm/keys',
				label: 'Budgets',
				hint: 'Edit a key and add a budget.',
				done: c => some(c.budgetKeys)
			},
			{
				to: '/llm/keys',
				label: 'Model access',
				hint: 'Edit a key and pick its models.',
				done: c => some(c.modelLimitedKeys)
			}
		]
	},
	{
		id: 'overrides',
		title: 'Override policies per model',
		description: 'Use shared defaults and change them where a model needs it.',
		stage: 'day2',
		surface: 'llm',
		steps: [
			{
				to: '/llm/policies',
				label: 'Default policies',
				hint: 'Turn on a policy for all models.',
				// API keys and CORS come from other steps and the Playground, not a choice of defaults.
				done: c =>
					c.llmPolicies === undefined
						? undefined
						: c.llmPolicies.some(id => id !== 'apiKey' && id !== 'cors')
			},
			{
				to: '/llm/models',
				label: 'Model policies',
				hint: 'Edit a model and change its policies.',
				done: c => some(c.modelPolicies)
			}
		]
	},
	{
		id: 'monitor',
		needsDatabase: true,
		title: 'Monitor models and budgets',
		description: 'Check requests and cost per model, and budget use per key.',
		stage: 'day2',
		surface: 'llm',
		steps: [
			{ to: '/llm/analytics', label: 'Analytics' },
			{ to: '/llm/keys', label: 'Budget use' }
		]
	},
	{
		id: 'guardrailLogs',
		title: 'Monitor guardrails',
		description: 'Add guardrails and review their hits in Logs.',
		stage: 'day2',
		surface: 'llm',
		steps: [
			{
				to: '/llm/guardrails',
				search: { guard: 'request:new' },
				label: 'Guardrails',
				done: c => c.llmPolicies?.includes('guardrails')
			},
			logs
		]
	},
	{
		id: 'debug',
		title: 'Find errors and traces',
		description: 'Turn on tracing and find failed requests in Logs.',
		stage: 'day2',
		surface: 'llm',
		steps: [
			{
				to: '/settings/observability',
				hash: 'tracing',
				label: 'Tracing',
				done: c => c.frontendPolicies?.includes('tracing')
			},
			logs
		]
	}
];

/** Which steps are done, and the index of the first one left (-1 once all are done). */
export function flowProgress(flow: Flow, config: FlowConfig | undefined, visited: string[]) {
	const done = flow.steps.map(
		step =>
			stepCheck(step, config) ??
			(stepVisitable(flow, step, config) ? visited.includes(step.to) : false)
	);
	return { done, next: done.indexOf(false) };
}

/**
 * Whether a visit can mark the step done: it has no check, or its check can't be read.
 * A shared page needs the check, since one visit would finish every step on it.
 */
export function stepVisitable(flow: Flow, step: FlowStep, config: FlowConfig | undefined) {
	return (
		!step.done || Boolean(config && flow.steps.filter(other => other.to === step.to).length === 1)
	);
}

/** The step's config check, or undefined when it has none or the config can't tell. */
export function stepCheck(step: FlowStep, config: FlowConfig | undefined) {
	return step.done && config ? step.done(config) : undefined;
}

/**
 * A goal is complete when the config shows every checkable step, and its other steps
 * were walked once, which `finished` records.
 */
export function flowComplete(flow: Flow, config: FlowConfig | undefined, finished: boolean) {
	if (!config) return false;
	return flow.steps.every(step => stepCheck(step, config) ?? finished);
}

/** Goals not yet complete, in stage order. */
export function suggestedFlows(
	config: FlowConfig | undefined,
	finished: string[],
	exclude?: string
) {
	return shownFlows(config).filter(
		flow => flow.id !== exclude && !flowComplete(flow, config, finished.includes(flow.id))
	);
}

/**
 * The goals this gateway can do, and this user can track: a goal with a check on a shared
 * page that can't be read could never finish.
 */
export function shownFlows(config: FlowConfig | undefined, database = config?.database) {
	return flows.filter(
		flow =>
			(!flow.needsDatabase || database !== false) &&
			!flow.steps.some(
				step =>
					step.done &&
					config &&
					stepCheck(step, config) === undefined &&
					!stepVisitable(flow, step, config)
			)
	);
}
