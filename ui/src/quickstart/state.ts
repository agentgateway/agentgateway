// Quickstart progress, kept in localStorage. Pure, so `node --test` can load it.

export type FlowId = 'llm' | 'secure' | 'mcp';
export type StepId =
	| 'model'
	| 'chat'
	| 'keys'
	| 'client'
	| 'logs'
	| 'guardrails'
	| 'rate-limit'
	| 'server'
	| 'tools-policy'
	| 'call'
	| 'summary';

export const flowSteps: Record<FlowId, StepId[]> = {
	llm: ['model', 'chat', 'keys', 'client', 'logs', 'summary'],
	secure: ['model', 'guardrails', 'keys', 'rate-limit', 'summary'],
	mcp: ['server', 'tools-policy', 'call', 'summary']
};

export const flowIds = Object.keys(flowSteps) as FlowId[];

export type ChatMessage = { role: 'user' | 'assistant'; content: string; tag?: string };

export type CreatedResource = { kind: string; id: string; snapshot: string; createdAt: string };

export type QuickstartState = {
	version: 1;
	activeFlow?: FlowId;
	upstream: {
		llm: 'mock' | 'provider';
		provider?: string;
		model?: string;
		mcp: 'demo' | 'own';
		mcpUrl?: string;
	};
	flows: Partial<Record<FlowId, { step: StepId; furthest: StepId; completedAt?: string }>>;
	/** Step requirements met by a live result; shared steps share them across flows. */
	done: Partial<Record<StepId, boolean>>;
	resources: Record<string, CreatedResource>;
	drafts: Record<string, unknown>;
	chats: Partial<Record<FlowId, ChatMessage[]>>;
	/** Tool names seen on the MCP endpoint, so a hidden tool can still be listed. */
	toolsSeen?: string[];
	demoKey?: string;
	welcomeDismissed?: boolean;
};

export const storageKey = 'agentgateway.quickstart.v1';

export function emptyState(): QuickstartState {
	return {
		version: 1,
		upstream: { llm: 'mock', mcp: 'demo' },
		flows: {},
		done: {},
		resources: {},
		drafts: {},
		chats: {}
	};
}

export function parseState(text: string | null): QuickstartState {
	if (!text) return emptyState();
	try {
		const parsed = JSON.parse(text) as Partial<QuickstartState>;
		if (parsed?.version !== 1) return emptyState();
		const empty = emptyState();
		return {
			...empty,
			...parsed,
			upstream: { ...empty.upstream, ...parsed.upstream },
			flows: parsed.flows ?? {},
			done: parsed.done ?? {},
			resources: parsed.resources ?? {},
			drafts: parsed.drafts ?? {},
			chats: parsed.chats ?? {}
		};
	} catch {
		return emptyState();
	}
}

export function isFlowId(value: unknown): value is FlowId {
	return typeof value === 'string' && value in flowSteps;
}

/** The step to show: the URL's when it is at or before the furthest step reached. */
export function resolveStep(state: QuickstartState, flow: FlowId, requested?: string): StepId {
	const steps = flowSteps[flow];
	const progress = state.flows[flow];
	const furthest = Math.max(0, steps.indexOf(progress?.furthest ?? steps[0]));
	const index = steps.indexOf(requested as StepId);
	if (index >= 0) return steps[Math.min(index, furthest)];
	return progress?.step && steps.includes(progress.step) ? progress.step : steps[0];
}

/** Moves to a step, extending `furthest` when it is the next one forward. */
export function moveTo(state: QuickstartState, flow: FlowId, step: StepId): QuickstartState {
	const steps = flowSteps[flow];
	const previous = state.flows[flow];
	const furthest =
		steps.indexOf(step) > steps.indexOf(previous?.furthest ?? steps[0])
			? step
			: (previous?.furthest ?? steps[0]);
	const completedAt =
		previous?.completedAt ?? (step === 'summary' ? new Date().toISOString() : undefined);
	return {
		...state,
		activeFlow: flow,
		flows: { ...state.flows, [flow]: { step, furthest, completedAt } }
	};
}

export function flowProgress(state: QuickstartState, flow: FlowId) {
	const progress = state.flows[flow];
	const steps = flowSteps[flow];
	if (!progress) return { status: 'new' as const, index: 0, total: steps.length - 1 };
	if (progress.completedAt) {
		return { status: 'done' as const, index: steps.length - 1, total: steps.length - 1 };
	}
	return {
		status: 'started' as const,
		index: steps.indexOf(progress.step),
		total: steps.length - 1
	};
}

/** JSON with sorted keys, so two equal values always compare equal as text. */
export function canonicalJson(value: unknown): string {
	return JSON.stringify(sortKeys(value));
}

function sortKeys(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(sortKeys);
	if (value && typeof value === 'object') {
		return Object.fromEntries(
			Object.keys(value)
				.sort()
				.filter(key => (value as Record<string, unknown>)[key] !== undefined)
				.map(key => [key, sortKeys((value as Record<string, unknown>)[key])])
		);
	}
	return value;
}

/** The live value cut down to the fields the snapshot has, so server-added fields are ignored. */
export function pickLike(live: unknown, shape: unknown): unknown {
	if (!shape || typeof shape !== 'object' || Array.isArray(shape)) return live;
	if (!live || typeof live !== 'object' || Array.isArray(live)) return live;
	return Object.fromEntries(
		Object.keys(shape).map(key => [
			key,
			pickLike((live as Record<string, unknown>)[key], (shape as Record<string, unknown>)[key])
		])
	);
}

export function isEdited(live: unknown, snapshot: string) {
	const shape = JSON.parse(snapshot) as unknown;
	return canonicalJson(pickLike(live, shape)) !== snapshot;
}

export function appendChat(messages: ChatMessage[] | undefined, ...next: ChatMessage[]) {
	return [...(messages ?? []), ...next].slice(-20);
}
