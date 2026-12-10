// Counts from the live config that tell which goal steps are done; unset when the kind is hidden.
export type FlowConfig = {
	models?: number;
	apiKeys?: number;
	llmPolicies?: string[];
	mcpServers?: number;
	// Authorization and tool access policies only.
	mcpPolicies?: number;
	routes?: number;
};

export type FlowStep = {
	to: string;
	label: string;
	hash?: string;
	search?: Record<string, string>;
	// Without a check, or when it returns undefined, the step is done once visited during the goal.
	done?: (config: FlowConfig) => boolean | undefined;
};

const some = (count: number | undefined) => (count === undefined ? undefined : count > 0);

export type Flow = {
	id: string;
	title: string;
	description: string;
	surface: 'llm' | 'mcp' | 'traffic';
	steps: FlowStep[];
};

export const flows: Flow[] = [
	{
		id: 'model',
		title: 'Try a model',
		description: 'Connect a model and send it a prompt.',
		surface: 'llm',
		steps: [
			{ to: '/llm/models', hash: 'add=model', label: 'Models', done: c => some(c.models) },
			{ to: '/llm/playground', label: 'Chat Playground' },
			{ to: '/llm/logs', label: 'Logs' }
		]
	},
	{
		id: 'secure',
		title: 'Secure model access',
		description: 'Add guardrails, keys and a rate limit.',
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
			{ to: '/llm/playground', label: 'Chat Playground' }
		]
	},
	{
		id: 'mcp',
		title: 'Connect MCP tools',
		description: 'Connect a server and call its tools.',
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
			{ to: '/mcp/playground', label: 'Tool Playground' }
		]
	},
	{
		id: 'traffic',
		title: 'Route traffic',
		description: 'Send HTTP traffic to your backends.',
		surface: 'traffic',
		steps: [{ to: '/traffic/routes', label: 'Routes', done: c => some(c.routes) }]
	}
];

/** Which steps are done, and the index of the first one left (-1 once all are done). */
export function flowProgress(flow: Flow, config: FlowConfig | undefined, visited: string[]) {
	const done = flow.steps.map(
		step => stepCheck(step, config) ?? (!step.done || config ? visited.includes(step.to) : false)
	);
	return { done, next: done.indexOf(false) };
}

/** The step's config check, or undefined when it has none or the config can't tell. */
export function stepCheck(step: FlowStep, config: FlowConfig | undefined) {
	return step.done && config ? step.done(config) : undefined;
}
