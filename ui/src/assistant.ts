// The scripted assistant: types, registry, matching, replies and storage.
// Pure TypeScript with no React or icon imports, so `node --test` can load it.

export type KeyMode = 'strict' | 'optional' | 'permissive';

/** Facts about the gateway. A count is null when it is unknown, such as a kind the user may not read. */
export type AssistantContext = {
	loading: boolean;
	error: string | null;
	path: string;
	dump: boolean;
	readOnly: boolean;
	reloadFailed: boolean;
	llm: boolean;
	mcp: boolean;
	traffic: boolean;
	models: number | null;
	modelNames: string[];
	providers: number | null;
	keys: number | null;
	/** null: no key policy. undefined: the policy can't be read. */
	keyMode: KeyMode | null | undefined;
	guardrails: boolean;
	rateLimit: boolean;
	mcpServers: number | null;
	mcpPolicies: number | null;
	gateways: number | null;
	routes: number | null;
	logStore: boolean;
	logCount: number | null;
	llmCors: boolean;
	llmUrl: string | null;
	mcpUrl: string | null;
	user: string | null;
	ext: Record<string, unknown>;
};

export const emptyContext: AssistantContext = {
	loading: false,
	error: null,
	path: '/',
	dump: false,
	readOnly: false,
	reloadFailed: false,
	llm: false,
	mcp: false,
	traffic: false,
	models: null,
	modelNames: [],
	providers: null,
	keys: null,
	keyMode: undefined,
	guardrails: false,
	rateLimit: false,
	mcpServers: null,
	mcpPolicies: null,
	gateways: null,
	routes: null,
	logStore: false,
	logCount: null,
	llmCors: true,
	llmUrl: null,
	mcpUrl: null,
	user: null,
	ext: {}
};

export type Predicate = (ctx: AssistantContext) => boolean;

export type AreaKey =
	| 'start'
	| 'models'
	| 'playground'
	| 'keys'
	| 'client'
	| 'guardrails'
	| 'policies'
	| 'logs'
	| 'mcp'
	| 'traffic'
	| 'settings'
	| 'trouble'
	| 'meta';

export type BlockState = 'ok' | 'warn' | 'bad' | 'info';

export type Block =
	| { type: 'text'; text: string }
	| { type: 'steps'; items: string[] }
	| { type: 'status'; state: BlockState; title: string; text?: string }
	| {
			type: 'links';
			to: string[];
			docs?: string;
			docsLabel?: string;
			/** Adds the sidebar's Feedback link. */
			feedback?: boolean;
	  }
	| { type: 'checklist'; title?: string; items: string[] }
	| { type: 'stats'; items: string[] }
	| { type: 'diagram'; name: string }
	| { type: 'choices'; intents: string[] };

const blockStates = new Set<unknown>(['ok', 'warn', 'bad', 'info']);

/** What a reply can read besides the facts. */
export type ReplyEnv = {
	productName: string | null;
	greetingChecks: string[];
	near: string[];
	page: PageEntry | null;
};

export type Variant = {
	id: string;
	when?: Predicate;
	/** The reply tells the user to change config. */
	edits?: boolean;
	blocks: (ctx: AssistantContext, env: ReplyEnv) => Block[];
	followUps: string[] | ((ctx: AssistantContext, env: ReplyEnv) => string[]);
};

export type Intent = {
	id: string;
	area: AreaKey;
	title: string;
	phrases: string[];
	/** Route prefixes where this intent is offered first. */
	pages?: string[];
	/** False hides the intent everywhere. */
	when?: Predicate;
	/** Another intent id that answers in its place. */
	alias?: (ctx: AssistantContext) => string | null;
	/** Never a button: reached by typing or by the app. */
	typedOnly?: boolean;
	/** Never matched or offered: the greeting, the fallback and the "did you mean" reply. */
	internal?: boolean;
	variants: Variant[];
};

export type Destination = {
	to: string;
	label: string;
	icon: string;
	/** The area that must be on, else the link opens its "Set up" page. */
	area?: 'llm' | 'mcp' | 'traffic';
	/** The sidebar shows it in control plane mode. */
	dump?: boolean;
	search?: Record<string, string>;
	hash?: string;
};

export type Check = { label: string; done: Predicate; to: string };
export type Stat = {
	label: string;
	icon: string;
	value: (ctx: AssistantContext) => number | null;
	to: string;
	when?: Predicate;
};
export type DiagramNode = { icon: string; label: string; on?: Predicate };
export type Diagram = { nodes: DiagramNode[] };
export type PageEntry = {
	paths: string[];
	text: (ctx: AssistantContext) => string;
	followUps: string[];
};
export type NextRule = {
	when: Predicate;
	intent: string;
	blocks?: (ctx: AssistantContext) => Block[];
	/** The step tells the user to change config. */
	edits?: boolean;
	/** For an extension rule: goes ahead of the built-in rule with this intent, else before the last rule. */
	before?: string;
};

export type AssistantExtension = {
	productName?: string;
	docsUrl?: (path: string) => string;
	intents?: Intent[];
	variants?: Record<string, Variant[]>;
	followUps?: Record<string, string[]>;
	destinations?: Record<string, Destination>;
	checks?: Record<string, Check>;
	stats?: Record<string, Stat>;
	diagrams?: Record<string, Diagram>;
	greetingChecks?: string[];
	nextSteps?: NextRule[];
	pages?: Record<string, PageEntry>;
	/** A hook; its result becomes ctx.ext. Called on every render, so hook order stays stable. */
	useFacts?: () => Record<string, unknown>;
	canVisit?: (to: string, ctx: AssistantContext) => boolean;
};

export type Catalogue = {
	intents: Intent[];
	pages: PageEntry[];
	/** The last rule always matches. */
	nextSteps: NextRule[];
	greetingChecks: (ctx: AssistantContext) => string[];
};

export type Registry = {
	intents: Intent[];
	byId: Map<string, Intent>;
	destinations: Record<string, Destination>;
	checks: Record<string, Check>;
	stats: Record<string, Stat>;
	diagrams: Record<string, Diagram>;
	pages: PageEntry[];
	nextSteps: NextRule[];
	greetingChecks: (ctx: AssistantContext) => string[];
	productName: string | null;
	docsUrl: (path: string) => string;
	canVisit?: (to: string, ctx: AssistantContext) => boolean;
	useFacts?: () => Record<string, unknown>;
};

export const docsBase = 'https://agentgateway.dev/docs/standalone/latest/';

/** Adds the `documentation/` prefix the docs sites serve without a redirect; `reference/` has none. */
export function docsPath(path: string) {
	return path.startsWith('documentation/') || path.startsWith('reference/')
		? path
		: `documentation/${path}`;
}

export const feedbackUrl =
	'https://github.com/agentgateway/agentgateway/issues/new?title=UI%20feedback%3A%20&body=Thanks%20for%20trying%20the%20agentgateway%20UI.%0A%0AWhat%20happened%3F%0A%0AWhat%20did%20you%20expect%20instead%3F%0A%0AAny%20screenshots%2C%20logs%2C%20or%20config%20that%20would%20help%3F';

// In-app pages. Icon names match the sidebar entry each one opens.
export const baseDestinations = {
	home: { to: '/', label: 'Home', icon: 'Home', dump: true },
	models: { to: '/llm/models', label: 'Models', icon: 'Bot', area: 'llm', dump: true },
	addModel: {
		to: '/llm/models',
		label: 'Add a model',
		icon: 'Bot',
		area: 'llm',
		hash: 'add=model'
	},
	providers: { to: '/llm/providers', label: 'Providers', icon: 'Boxes', area: 'llm' },
	llmPolicies: { to: '/llm/policies', label: 'LLM Policies', icon: 'Bolt', area: 'llm' },
	guardrails: { to: '/llm/guardrails', label: 'Guardrails', icon: 'Shield', area: 'llm' },
	keys: { to: '/llm/keys', label: 'Virtual API Keys', icon: 'KeyRound', area: 'llm' },
	costs: { to: '/llm/costs', label: 'Costs', icon: 'Coins', area: 'llm' },
	analytics: { to: '/llm/analytics', label: 'Analytics', icon: 'BarChart3', area: 'llm' },
	logs: { to: '/llm/logs', label: 'Logs', icon: 'ScrollText', area: 'llm' },
	clientSetup: {
		to: '/llm/client-setup',
		label: 'Client Setup',
		icon: 'Cable',
		area: 'llm',
		dump: true
	},
	playground: { to: '/llm/playground', label: 'Chat Playground', icon: 'Play', area: 'llm' },
	mcpServers: { to: '/mcp/servers', label: 'MCP Servers', icon: 'Server', area: 'mcp' },
	addMcpServer: {
		to: '/mcp/servers',
		label: 'Add an MCP server',
		icon: 'Server',
		area: 'mcp',
		search: { server: 'new' }
	},
	mcpPolicies: { to: '/mcp/policies', label: 'MCP Policies', icon: 'ShieldCheck', area: 'mcp' },
	mcpPlayground: { to: '/mcp/playground', label: 'Tool Playground', icon: 'Play', area: 'mcp' },
	gateways: { to: '/traffic/gateways', label: 'Gateways', icon: 'Network', area: 'traffic' },
	routes: { to: '/traffic/routes', label: 'Routes', icon: 'Route', area: 'traffic', dump: true },
	cel: { to: '/cel', label: 'CEL Playground', icon: 'Braces', dump: true },
	rawConfig: { to: '/raw-config', label: 'Raw Configuration', icon: 'FileCode2' },
	settingsUi: { to: '/settings/ui', label: 'Settings', icon: 'SlidersHorizontal' },
	settingsObs: {
		to: '/settings/observability',
		label: 'Observability',
		icon: 'SlidersHorizontal'
	},
	llmStart: { to: '/llm/get-started', label: 'Set up LLM', icon: 'Bot' },
	mcpStart: { to: '/mcp/get-started', label: 'Set up MCP', icon: 'Server' },
	trafficStart: { to: '/traffic/get-started', label: 'Set up traffic', icon: 'Network' }
} satisfies Record<string, Destination>;

export type DestinationKey = keyof typeof baseDestinations;

const areaStart = { llm: 'llmStart', mcp: 'mcpStart', traffic: 'trafficStart' } as const;

const some = (value: number | null) => value != null && value > 0;

export const baseChecks: Record<string, Check> = {
	llmOn: { label: 'Switch on LLM', done: ctx => ctx.llm, to: 'llmStart' },
	model: { label: 'Add a model', done: ctx => some(ctx.models), to: 'addModel' },
	key: { label: 'Create a virtual API key', done: ctx => some(ctx.keys), to: 'keys' },
	keyRequired: { label: 'Require a key', done: ctx => ctx.keyMode === 'strict', to: 'keys' },
	guardrail: { label: 'Add a guardrail', done: ctx => ctx.guardrails, to: 'guardrails' },
	logs: { label: 'Turn on logs', done: ctx => ctx.logStore, to: 'rawConfig' },
	firstRequest: { label: 'Send a request', done: ctx => some(ctx.logCount), to: 'playground' },
	mcpOn: { label: 'Switch on MCP', done: ctx => ctx.mcp, to: 'mcpStart' },
	mcpServer: { label: 'Add an MCP server', done: ctx => some(ctx.mcpServers), to: 'addMcpServer' },
	mcpPolicy: { label: 'Add a tool policy', done: ctx => some(ctx.mcpPolicies), to: 'mcpPolicies' }
};

export const baseStats: Record<string, Stat> = {
	models: {
		label: 'Models',
		icon: 'Bot',
		value: ctx => ctx.models,
		to: 'models',
		when: ctx => ctx.llm
	},
	keys: {
		label: 'Virtual API Keys',
		icon: 'KeyRound',
		value: ctx => ctx.keys,
		to: 'keys',
		when: ctx => ctx.llm
	},
	mcpServers: {
		label: 'MCP Servers',
		icon: 'Server',
		value: ctx => ctx.mcpServers,
		to: 'mcpServers',
		when: ctx => ctx.mcp
	},
	routes: {
		label: 'Routes',
		icon: 'Route',
		value: ctx => ctx.routes,
		to: 'routes',
		when: ctx => ctx.traffic
	}
};

export const baseDiagrams: Record<string, Diagram> = {
	llmPath: {
		nodes: [
			{ icon: 'Cable', label: 'Your app' },
			{ icon: 'KeyRound', label: 'Key check', on: ctx => some(ctx.keys) },
			{ icon: 'Shield', label: 'Guardrails', on: ctx => ctx.guardrails },
			{ icon: 'Bot', label: 'Model', on: ctx => some(ctx.models) },
			{ icon: 'Boxes', label: 'Provider' }
		]
	},
	keyFlow: {
		nodes: [
			{ icon: 'Cable', label: 'Your app' },
			{ icon: 'KeyRound', label: 'Virtual key' },
			{ icon: 'Home', label: 'Gateway' },
			{ icon: 'Boxes', label: 'Provider key' }
		]
	},
	mcpPath: {
		nodes: [
			{ icon: 'Cable', label: 'Agent' },
			{ icon: 'ShieldCheck', label: 'Tool policy', on: ctx => some(ctx.mcpPolicies) },
			{ icon: 'Home', label: 'Gateway' },
			{ icon: 'Server', label: 'MCP servers', on: ctx => some(ctx.mcpServers) }
		]
	}
};

// #region Extension

let extension: AssistantExtension | undefined;

/** Set once, before the app renders. */
export function registerAssistantExtension(next: AssistantExtension) {
	extension = next;
}

export function assistantExtension() {
	return extension;
}

// #endregion

// #region Registry

export function buildRegistry(catalogue: Catalogue, ext?: AssistantExtension): Registry {
	const intents = catalogue.intents.map(intent => ({ ...intent }));
	for (const added of ext?.intents ?? []) {
		const index = intents.findIndex(intent => intent.id === added.id);
		if (index >= 0) intents[index] = { ...added };
		else intents.push({ ...added });
	}
	for (const intent of intents) {
		const front = ext?.variants?.[intent.id] ?? [];
		const extra = ext?.followUps?.[intent.id] ?? [];
		intent.variants = [...front, ...intent.variants].map(variant =>
			extra.length ? { ...variant, followUps: appendFollowUps(variant.followUps, extra) } : variant
		);
	}
	const base = catalogue.nextSteps;
	const nextSteps = base.slice(0, -1);
	const rest: NextRule[] = [];
	for (const rule of ext?.nextSteps ?? []) {
		const index = nextSteps.findIndex(item => item.intent === rule.before && base.includes(item));
		if (index >= 0) nextSteps.splice(index, 0, rule);
		else rest.push(rule);
	}
	nextSteps.push(...rest, ...base.slice(-1));
	const pages = [...catalogue.pages, ...Object.values(ext?.pages ?? {})];
	const registry: Registry = {
		intents,
		byId: new Map(intents.map(intent => [intent.id, intent])),
		destinations: { ...baseDestinations, ...ext?.destinations },
		checks: { ...baseChecks, ...ext?.checks },
		stats: { ...baseStats, ...ext?.stats },
		diagrams: { ...baseDiagrams, ...ext?.diagrams },
		pages,
		nextSteps,
		greetingChecks: ctx => [...catalogue.greetingChecks(ctx), ...(ext?.greetingChecks ?? [])],
		productName: ext?.productName ?? null,
		docsUrl: path => (ext?.docsUrl ?? (full => `${docsBase}${full}`))(docsPath(path)),
		canVisit: ext?.canVisit,
		useFacts: ext?.useFacts
	};
	const next = registry.byId.get('next');
	if (next) next.variants = [...next.variants, ...nextVariants(registry)];
	return registry;
}

function appendFollowUps(followUps: Variant['followUps'], extra: string[]): Variant['followUps'] {
	if (typeof followUps === 'function') return (ctx, env) => [...followUps(ctx, env), ...extra];
	return [...followUps, ...extra];
}

// One `next` reply per rule, so the reply always agrees with the suggested next step.
function nextVariants(registry: Registry): Variant[] {
	return registry.nextSteps.map(rule => ({
		id: `rule-${rule.intent}`,
		when: ctx => nextRule(registry, ctx) === rule,
		edits: rule.edits === true,
		blocks: (ctx, env) => [
			...(rule.blocks?.(ctx) ?? [
				{ type: 'text' as const, text: 'Try this next.' },
				{ type: 'choices' as const, intents: [rule.intent] }
			]),
			{ type: 'checklist' as const, items: env.greetingChecks }
		],
		followUps: [rule.intent, 'status']
	}));
}

export function intentVisible(
	registry: Registry,
	intent: Intent | undefined,
	ctx: AssistantContext
) {
	if (!intent || intent.internal) return false;
	if (intent.when && !intent.when(ctx)) return false;
	if (intent.pages?.length && registry.canVisit) {
		return intent.pages.some(page => registry.canVisit?.(page, ctx));
	}
	return true;
}

function nextRule(registry: Registry, ctx: AssistantContext) {
	const rules = registry.nextSteps;
	return (
		rules.find(
			rule => rule.when(ctx) && intentVisible(registry, registry.byId.get(rule.intent), ctx)
		) ?? rules[rules.length - 1]
	);
}

export function nextStep(registry: Registry, ctx: AssistantContext) {
	return nextRule(registry, ctx).intent;
}

export function pageFor(registry: Registry, path: string): PageEntry | null {
	let best: { entry: PageEntry; length: number } | null = null;
	for (const entry of registry.pages) {
		for (const prefix of entry.paths) {
			const hit = prefix === '/' ? path === '/' : path === prefix || path.startsWith(`${prefix}/`);
			if (hit && (!best || prefix.length > best.length)) best = { entry, length: prefix.length };
		}
	}
	return best?.entry ?? null;
}

// #endregion

// #region Matching

const stopWords = new Set([
	'a',
	'an',
	'the',
	'my',
	'i',
	'im',
	'me',
	'do',
	'does',
	'did',
	'how',
	'to',
	'is',
	'are',
	'am',
	'could',
	'please',
	'and',
	'of',
	'it',
	'its',
	'be',
	'your',
	'so',
	'just',
	'would',
	'should',
	'will',
	'about'
]);

const synonyms: Array<[RegExp, string]> = [
	[/\bapi keys?\b/g, 'key'],
	[/\b(access|bearer) tokens?\b/g, 'key'],
	[/\bcredentials?\b/g, 'key'],
	[/\bai models?\b/g, 'model'],
	[/\bllms?\b/g, 'model'],
	[/\btool servers?\b/g, 'mcp server'],
	[/\b(errors?|broken|not working|fails|failing)\b/g, 'failed']
];

function stem(word: string) {
	if (word.length > 4 && word.endsWith('ies')) return `${word.slice(0, -3)}y`;
	if (word.length > 3 && word.endsWith('s') && !word.endsWith('ss')) return word.slice(0, -1);
	return word;
}

/** Lower case, no punctuation, synonyms applied, stop words dropped, each word singular. */
export function normalise(text: string): string[] {
	let value = text
		.toLowerCase()
		.replace(/['’]/g, '')
		.replace(/[^a-z0-9]+/g, ' ')
		.trim();
	for (const [pattern, replacement] of synonyms) value = value.replace(pattern, replacement);
	return value
		.split(' ')
		.filter(word => word && !stopWords.has(word))
		.map(stem);
}

export type MatchResult =
	| { kind: 'match'; id: string }
	| { kind: 'choose'; ids: string[] }
	| { kind: 'none'; near: string[] };

function phraseScore(input: string[], phrase: string[]) {
	if (!phrase.length || !input.length) return 0;
	const joined = ` ${input.join(' ')} `;
	const wanted = ` ${phrase.join(' ')} `;
	if (joined === wanted) return 20 + phrase.length;
	if (joined.includes(wanted)) return 3 + 2 * phrase.length;
	if (phrase.every(word => input.includes(word))) return 2 + 2 * phrase.length;
	// A short input inside a longer phrase: "key" is close to "virtual key".
	if (input.every(word => phrase.includes(word))) return 3;
	return 0;
}

/** 2 for the same word, 1 for one typo: two letters swapped, one added or dropped, or one changed. */
function wordScore(a: string, b: string) {
	if (a === b) return 2;
	if (Math.min(a.length, b.length) < 3 || Math.abs(a.length - b.length) > 1) return 0;
	let i = 0;
	while (a[i] === b[i]) i++;
	const sameLength = a.length === b.length;
	if (sameLength && a[i] === b[i + 1] && a[i + 1] === b[i] && a.slice(i + 2) === b.slice(i + 2)) {
		return 1;
	}
	// A changed letter needs 5+ letters, so "slow" and "show" stay apart.
	if (Math.min(a.length, b.length) < (sameLength ? 5 : 4)) return 0;
	const [long, short] = a.length >= b.length ? [a, b] : [b, a];
	return long.slice(i + 1) === short.slice(sameLength ? i + 1 : i) ? 1 : 0;
}

/** Edit distance with swapped neighbours counted as one edit, capped at max + 1. */
function editDistance(a: string, b: string, max: number, changeCost: number) {
	if (Math.abs(a.length - b.length) > max) return max + 1;
	const rows = [...Array(a.length + 1)].map((_, i) => [i, ...Array(b.length).fill(0)]);
	for (let j = 1; j <= b.length; j++) rows[0][j] = j;
	for (let i = 1; i <= a.length; i++) {
		for (let j = 1; j <= b.length; j++) {
			const cost = a[i - 1] === b[j - 1] ? 0 : changeCost;
			rows[i][j] = Math.min(rows[i - 1][j] + 1, rows[i][j - 1] + 1, rows[i - 1][j - 1] + cost);
			if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) {
				rows[i][j] = Math.min(rows[i][j], rows[i - 2][j - 2] + 1);
			}
		}
	}
	return Math.min(rows[a.length][b.length], max + 1);
}

const vocabularies = new WeakMap<Registry, string[]>();

/** Every word in a title, phrase or synonym, sorted so corrections are stable. */
function vocabulary(registry: Registry) {
	let words = vocabularies.get(registry);
	if (!words) {
		const all = [
			...registry.intents.flatMap(intent => [intent.title, ...intent.phrases].flatMap(normalise)),
			...synonyms.flatMap(([pattern]) => pattern.source.match(/[a-z]{4,}/g) ?? []).map(stem)
		];
		words = [...new Set(all)].sort();
		vocabularies.set(registry, words);
	}
	return words;
}

/**
 * Swap an unknown word of 4+ letters for the closest known one: 1 edit, or 2 for 7+ letters.
 * A changed letter needs 5+ letters, so "slow" never becomes "show".
 */
export function correctTypos(input: string[], registry: Registry) {
	const words = vocabulary(registry);
	const known = new Set(words);
	return input.map(word => {
		if (word.length < 4 || known.has(word) || /\d/.test(word)) return word;
		const max = word.length >= 7 ? 2 : 1;
		const changeCost = word.length >= 5 ? 1 : 2;
		let best = word;
		let bestScore = Number.POSITIVE_INFINITY;
		for (const candidate of words) {
			if (candidate.length < 4) continue;
			const distance = editDistance(word, candidate, max, changeCost);
			if (distance > max) continue;
			// Fewer edits win, then the same first letter, then the closer length, then sorted order.
			const score =
				distance * 100 +
				(candidate[0] === word[0] ? 0 : 10) +
				Math.abs(candidate.length - word.length);
			if (score < bestScore) {
				best = candidate;
				bestScore = score;
			}
		}
		return best;
	});
}

export function matchIntent(text: string, registry: Registry, ctx: AssistantContext): MatchResult {
	const typed = normalise(text);
	const corrected = correctTypos(typed, registry);
	// Run the synonyms again, so "not wroking" still reads as "failed".
	const input = corrected.some((word, i) => word !== typed[i])
		? normalise(corrected.join(' '))
		: typed;
	const scored = registry.intents
		.filter(intent => intentVisible(registry, intent, ctx))
		.map((intent, order) => {
			const title = normalise(intent.title);
			let score = 0;
			let length = 0;
			if (input.length && input.join(' ') === title.join(' ')) {
				score = 100;
				length = title.length;
			}
			for (const phrase of intent.phrases) {
				const words = normalise(phrase);
				const value = phraseScore(input, words);
				if (value > score || (value === score && value > 0 && words.length > length)) {
					score = value;
					length = words.length;
				}
			}
			// The page breaks ties between real matches, not a lone word inside a longer phrase.
			if (score > 3 && intent.pages?.some(page => ctx.path.startsWith(page))) score += 2;
			return { intent, score, length, order };
		})
		.filter(item => item.score > 0)
		.sort((a, b) => b.score - a.score || b.length - a.length || a.order - b.order);
	const top = scored[0];
	if (!top || top.score < 3) {
		const near = registry.intents
			.filter(intent => intentVisible(registry, intent, ctx) && !intent.typedOnly)
			.map((intent, order) => ({
				id: intent.id,
				order,
				score: Math.max(
					...[intent.title, ...intent.phrases].map(phrase =>
						normalise(phrase).reduce(
							(sum, word) => sum + Math.max(0, ...input.map(typed => wordScore(typed, word))),
							0
						)
					)
				)
			}))
			.filter(item => item.score > 0)
			.sort((a, b) => b.score - a.score || a.order - b.order)
			.slice(0, 3)
			.map(item => item.id);
		return { kind: 'none', near };
	}
	const second = scored[1];
	if (!second || top.score - second.score >= 2) return { kind: 'match', id: top.intent.id };
	const ids = scored
		.filter(item => top.score - item.score <= 1)
		.slice(0, 3)
		.map(item => item.intent.id);
	return { kind: 'choose', ids };
}

// #endregion

// #region Replies

export type Reply = { intent: string; variant: string; blocks: Block[]; followUps: string[] };

export const readOnlyNote: Block = {
	type: 'status',
	state: 'info',
	title: 'This UI is read-only.',
	text: 'Change the config file, then come back.'
};

export function resolveReply(
	id: string,
	registry: Registry,
	ctx: AssistantContext,
	options: { near?: string[] } = {}
): Reply {
	let intent = registry.byId.get(id);
	for (let hop = 0; intent?.alias && hop < 4; hop++) {
		const target = intent.alias(ctx);
		if (!target || target === intent.id) break;
		intent = registry.byId.get(target);
	}
	if (!intent || (intent.when && !intent.when(ctx))) intent = registry.byId.get('fallback');
	if (!intent) return { intent: id, variant: 'none', blocks: [], followUps: [] };
	const env: ReplyEnv = {
		productName: registry.productName,
		greetingChecks: registry.greetingChecks(ctx),
		near: options.near ?? [],
		page: pageFor(registry, ctx.path)
	};
	const variant = intent.variants.find(item => !item.when || item.when(ctx));
	if (!variant) return { intent: intent.id, variant: 'none', blocks: [], followUps: [] };
	const blocks = variant.blocks(ctx, env);
	if (variant.edits && ctx.readOnly) blocks.unshift(readOnlyNote);
	const followUps =
		typeof variant.followUps === 'function' ? variant.followUps(ctx, env) : variant.followUps;
	return {
		intent: intent.id,
		variant: variant.id,
		blocks,
		followUps: unique(followUps).filter(item =>
			intentVisible(registry, registry.byId.get(item), ctx)
		)
	};
}

/** The suggestion row: the live next step, then the last reply's follow-ups, then page help. */
export function suggestions(
	registry: Registry,
	ctx: AssistantContext,
	last: { intent: string; followUps: string[] }
) {
	const next = nextStep(registry, ctx);
	const ids = last.intent === next ? [] : [next];
	for (const id of last.followUps) ids.push(id);
	const visible = unique(ids).filter(id => intentVisible(registry, registry.byId.get(id), ctx));
	// Page help keeps the last of the four slots, unless that was the last reply.
	const pageHelp =
		last.intent !== 'page.about' &&
		!visible.includes('page.about') &&
		pageFor(registry, ctx.path) &&
		intentVisible(registry, registry.byId.get('page.about'), ctx);
	return pageHelp ? [...visible.slice(0, 3), 'page.about'] : visible.slice(0, 4);
}

/** A link's page after area and permission checks; null when the user can't open it. */
export function resolveDestination(registry: Registry, key: string, ctx: AssistantContext) {
	let dest = registry.destinations[key];
	if (!dest) return null;
	if (ctx.dump) {
		if (!dest.dump) return null;
	} else if (dest.area && !ctx[dest.area]) {
		dest = registry.destinations[areaStart[dest.area]] ?? dest;
	}
	if (registry.canVisit && !registry.canVisit(dest.to, ctx)) return null;
	return dest;
}

/** The links a block shows, and whether permissions hid every one of them. */
export function resolveLinks(registry: Registry, keys: string[], ctx: AssistantContext) {
	const links: Destination[] = [];
	let denied = 0;
	for (const key of unique(keys)) {
		const dest = resolveDestination(registry, key, ctx);
		if (dest) {
			const search = JSON.stringify(dest.search);
			if (
				!links.some(
					link =>
						link.to === dest.to && link.hash === dest.hash && JSON.stringify(link.search) === search
				)
			)
				links.push(dest);
		} else if (registry.destinations[key] && !(ctx.dump && !registry.destinations[key].dump)) {
			denied += 1;
		}
	}
	return { links, deniedAll: keys.length > 0 && links.length === 0 && denied > 0 };
}

function unique<T>(values: T[]) {
	return [...new Set(values)];
}

// #endregion

// #region Storage

export const storageKey = 'agentgateway.assistant.v1';
export const messageCap = 100;

export type StoredMessage =
	| { id: string; role: 'user'; text: string; at: number }
	| {
			id: string;
			role: 'assistant';
			intent: string;
			variant: string;
			blocks: Block[];
			followUps: string[];
			at: number;
	  };

export type StoredChat = {
	v: 1;
	open: boolean;
	user: string | null;
	messages: StoredMessage[];
};

export const emptyChat: StoredChat = { v: 1, open: false, user: null, messages: [] };

/** A stored chat, or an empty one when the value is missing, from another version or malformed. */
export function parseChat(raw: string | null): StoredChat {
	if (!raw) return emptyChat;
	try {
		const value = JSON.parse(raw) as StoredChat;
		if (value?.v !== 1 || !Array.isArray(value.messages)) return emptyChat;
		if (!value.messages.every(validMessage)) return emptyChat;
		return {
			v: 1,
			open: value.open === true,
			user: typeof value.user === 'string' ? value.user : null,
			messages: capMessages(value.messages)
		};
	} catch {
		return emptyChat;
	}
}

function validMessage(message: StoredMessage) {
	if (!message || typeof message.id !== 'string') return false;
	if (message.role === 'user') return typeof message.text === 'string';
	return (
		message.role === 'assistant' &&
		typeof message.intent === 'string' &&
		strings(message.followUps) &&
		Array.isArray(message.blocks) &&
		message.blocks.every(validBlock)
	);
}

const strings = (value: unknown) =>
	Array.isArray(value) && value.every(item => typeof item === 'string');
const optionalString = (value: unknown) => value === undefined || typeof value === 'string';

function validBlock(block: Block) {
	switch (block?.type) {
		case 'text':
			return typeof block.text === 'string';
		case 'checklist':
			return strings(block.items) && optionalString(block.title);
		case 'steps':
		case 'stats':
			return strings(block.items);
		case 'status':
			return (
				blockStates.has(block.state) &&
				typeof block.title === 'string' &&
				optionalString(block.text)
			);
		case 'links':
			return strings(block.to) && optionalString(block.docs) && optionalString(block.docsLabel);
		case 'choices':
			return strings(block.intents);
		case 'diagram':
			return typeof block.name === 'string';
		default:
			return false;
	}
}

export function capMessages(messages: StoredMessage[]) {
	return messages.length > messageCap ? messages.slice(-messageCap) : messages;
}

/** The chat as the signed-in user sees it: another user's messages are dropped. */
export function chatForUser(chat: StoredChat, user: string | null): StoredChat {
	if (chat.user === user) return chat;
	return { ...chat, user, messages: [] };
}

export function serializeChat(chat: StoredChat) {
	return JSON.stringify({ ...chat, messages: capMessages(chat.messages) });
}

// #endregion
