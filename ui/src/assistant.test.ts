import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	type AssistantContext,
	type AssistantExtension,
	type Block,
	buildRegistry,
	chatForUser,
	correctTypos,
	docsBase,
	emptyContext,
	matchIntent,
	messageCap,
	nextStep,
	normalise,
	parseChat,
	type Registry,
	resolveLinks,
	resolveReply,
	type StoredChat,
	type StoredMessage,
	serializeChat,
	suggestions
} from '#assistant.ts';
import { assistantCatalogue } from '#assistantIntents.ts';

const registry = buildRegistry(assistantCatalogue);

// A gateway with LLM and MCP on and everything set up.
const full: AssistantContext = {
	...emptyContext,
	llm: true,
	mcp: true,
	traffic: true,
	models: 3,
	modelNames: ['fast', 'openai/*'],
	providers: 1,
	keys: 2,
	keyMode: 'strict',
	guardrails: true,
	rateLimit: true,
	mcpServers: 1,
	mcpPolicies: 1,
	gateways: 1,
	routes: 2,
	logStore: true,
	logCount: 5,
	llmUrl: 'http://localhost:4000',
	mcpUrl: 'http://localhost:3000/mcp'
};

const ctx = (patch: Partial<AssistantContext> = {}): AssistantContext => ({ ...full, ...patch });

const unknownCounts = ctx({
	models: null,
	providers: null,
	keys: null,
	keyMode: undefined,
	mcpServers: null,
	mcpPolicies: null,
	gateways: null,
	routes: null,
	logCount: null
});

// Contexts every reply is checked against.
const variety: AssistantContext[] = [
	ctx(),
	{ ...emptyContext },
	ctx({ models: 0, keys: 0, logCount: 0, guardrails: false }),
	ctx({ keys: 0 }),
	ctx({ keyMode: 'optional' }),
	ctx({ logStore: false, logCount: null }),
	ctx({ readOnly: true, models: 0 }),
	ctx({ reloadFailed: true }),
	ctx({ llmCors: false, rateLimit: false, mcpPolicies: 0 }),
	ctx({ dump: true, llm: false, mcp: false }),
	ctx({ user: 'ada@corp.test' }),
	unknownCounts
];

function blocksText(blocks: Block[]) {
	return blocks
		.flatMap(block => {
			if (block.type === 'text') return [block.text];
			if (block.type === 'steps') return block.items;
			if (block.type === 'status') return [block.title, block.text ?? ''];
			if (block.type === 'links') return [block.docsLabel ?? ''];
			return [];
		})
		.join(' ');
}

// #region Matching

test('each phrase keeps a word that means something', () => {
	const generic = new Set(normalise('what where why which when who this that there'));
	for (const intent of registry.intents) {
		for (const phrase of intent.phrases) {
			const words = normalise(phrase);
			assert.ok(words.length > 0, `"${phrase}" for ${intent.id} is all stop words`);
			assert.ok(
				words.length > 1 || !generic.has(words[0]),
				`"${phrase}" for ${intent.id} is one generic word`
			);
		}
	}
	const where = matchIntent('where are my keys', registry, ctx());
	assert.ok(!(where.kind === 'match' && where.id === 'page.about'), JSON.stringify(where));
});

test('each title matches its own intent', () => {
	for (const intent of registry.intents) {
		if (intent.internal || intent.typedOnly) continue;
		assert.deepEqual(matchIntent(intent.title, registry, ctx()), { kind: 'match', id: intent.id });
	}
});

test('each phrase matches its intent, or offers it among the choices', () => {
	const misses: string[] = [];
	for (const intent of registry.intents) {
		if (intent.internal) continue;
		for (const phrase of intent.phrases) {
			const result = matchIntent(phrase, registry, ctx({ path: '/nowhere' }));
			const ok =
				(result.kind === 'match' && result.id === intent.id) ||
				(result.kind === 'choose' && result.ids.includes(intent.id));
			if (!ok) misses.push(`"${phrase}" for ${intent.id} gave ${JSON.stringify(result)}`);
		}
	}
	assert.deepEqual(misses, []);
});

test('free text finds the right intent', () => {
	const cases: Array<[string, string]> = [
		['how do I add a model', 'models.add'],
		['why is my request 401', 'trouble.401'],
		['no logs showing', 'trouble.nologs'],
		['what is mcp', 'mcp.about'],
		['limit spend per key', 'keys.budget'],
		['my api key was lost', 'keys.lost'],
		['the model is not working', 'trouble.request'],
		['are you an AI?', 'about']
	];
	for (const [input, id] of cases) {
		assert.deepEqual(matchIntent(input, registry, ctx()), { kind: 'match', id }, input);
	}
});

test('punctuation, case and plurals do not change the match', () => {
	for (const input of ['How do I add a MODEL?', 'add models', 'Add   a model!!']) {
		assert.deepEqual(matchIntent(input, registry, ctx()), { kind: 'match', id: 'models.add' });
	}
});

test('the current page breaks a tie', () => {
	assert.deepEqual(matchIntent('policies', registry, ctx({ path: '/mcp/policies' })), {
		kind: 'match',
		id: 'mcp.policies'
	});
	assert.deepEqual(matchIntent('policies', registry, ctx({ path: '/llm/policies' })), {
		kind: 'match',
		id: 'policies.about'
	});
});

test('nonsense finds nothing and a lone word offers choices', () => {
	assert.deepEqual(matchIntent('asdf qwer', registry, ctx()), { kind: 'none', near: [] });
	const key = matchIntent('key', registry, ctx({ path: '/llm/models' }));
	assert.equal(key.kind, 'choose');
	assert.ok(
		key.kind === 'choose' && key.ids.every(id => id.startsWith('keys.')),
		JSON.stringify(key)
	);
});

test('a typo still offers the close topics', () => {
	const offered = (text: string) => {
		const result = matchIntent(text, registry, ctx({ path: '/' }));
		return result.kind === 'match'
			? [result.id]
			: result.kind === 'choose'
				? result.ids
				: result.near;
	};
	const guardrail = offered('guardrial');
	assert.ok(
		guardrail.includes('guardrails.about') || guardrail.includes('guardrails.add'),
		JSON.stringify(guardrail)
	);
	assert.ok(offered('provder').includes('models.providers'), JSON.stringify(offered('provder')));
	assert.equal(offered('virtual kyes')[0], 'keys.about');
});

test('a small typo still finds the intent', () => {
	const cases: Array<[string, string]> = [
		['creat a key', 'keys.create'],
		['add a modle', 'models.add'],
		['add a guardrial', 'guardrails.add'],
		['my api key was lsot', 'keys.lost'],
		['the modle is not wroking', 'trouble.request']
	];
	for (const [input, id] of cases) {
		assert.deepEqual(matchIntent(input, registry, ctx()), { kind: 'match', id }, input);
	}
});

test('typo correction leaves known and short words alone', () => {
	assert.deepEqual(correctTypos(['slow', 'show', 'key', 'kye', '401'], registry), [
		'slow',
		'show',
		'key',
		'kye',
		'401'
	]);
	assert.deepEqual(correctTypos(['modle', 'creat'], registry), ['model', 'create']);
	// Words too far from anything stay as typed.
	assert.deepEqual(correctTypos(['qwerty'], registry), ['qwerty']);
});

test('hidden intents never match', () => {
	const dump = ctx({ dump: true, llm: false, mcp: false });
	assert.notDeepEqual(matchIntent('Add a model', registry, dump), {
		kind: 'match',
		id: 'models.add'
	});
	const lost = registry.byId.get('keys.lost');
	assert.ok(lost);
	const hidden = buildRegistry(assistantCatalogue, { intents: [{ ...lost, when: () => false }] });
	assert.notDeepEqual(matchIntent('I lost a key', hidden, ctx()), {
		kind: 'match',
		id: 'keys.lost'
	});
});

// #endregion

// #region Replies

test('replies pick the variant for the facts', () => {
	const pick = (id: string, context: AssistantContext) =>
		resolveReply(id, registry, context).variant;
	assert.equal(pick('greeting', { ...emptyContext }), 'nothing-on');
	assert.equal(pick('greeting', ctx({ models: 0 })), 'no-models');
	assert.equal(pick('greeting', ctx({ dump: true })), 'dump');
	assert.equal(pick('greeting', ctx({ llm: false })), 'mcp-only');
	assert.equal(pick('greeting', ctx()), 'setup');
	assert.equal(pick('models.add', ctx({ llm: false })), 'llm-off');
	assert.equal(pick('models.add', ctx({ models: 0 })), 'no-models');
	assert.equal(pick('keys.create', ctx({ keys: 0 })), 'no-keys');
	assert.equal(pick('keys.require', ctx({ keyMode: 'optional' })), 'not-strict');
	assert.equal(pick('keys.require', ctx()), 'strict');
	const strictNoKeys = resolveReply('keys.require', registry, ctx({ keys: 0 }));
	assert.equal(strictNoKeys.variant, 'strict-no-keys');
	assert.deepEqual(
		strictNoKeys.blocks.flatMap(block => (block.type === 'status' ? [block.state] : [])),
		['warn']
	);
	// null: no key policy, so the warning is true. undefined: unknown, so no warning.
	assert.equal(pick('keys.require', ctx({ keyMode: null, keys: null })), 'not-strict');
	assert.equal(pick('keys.require', ctx({ keyMode: undefined, keys: 2 })), 'unknown');
	assert.equal(pick('trouble.401', ctx({ keyMode: null })), 'provider');
	assert.equal(pick('trouble.401', ctx({ keyMode: undefined })), 'unknown');
	assert.match(
		blocksText(resolveReply('keys.create', registry, ctx({ keys: 0, keyMode: null })).blocks),
		/Enable API key auth/
	);
	assert.doesNotMatch(
		blocksText(resolveReply('keys.create', registry, ctx({ keys: 0, keyMode: undefined })).blocks),
		/Enable API key auth/
	);
	assert.equal(pick('trouble.nologs', ctx({ logStore: false })), 'off');
	assert.equal(pick('trouble.save', ctx({ readOnly: true })), 'read-only');
	assert.equal(pick('settings.readonly', ctx({ dump: true })), 'dump');
	assert.equal(resolveReply('start', registry, ctx()).intent, 'next');
	assert.equal(
		resolveReply('guardrails.test', registry, ctx({ guardrails: false })).intent,
		'guardrails.add'
	);
	assert.equal(resolveReply('hello', registry, ctx()).intent, 'greeting');
});

test('the next step follows the rule ladder', () => {
	const ladder: Array<[Partial<AssistantContext>, string]> = [
		[{ dump: true }, 'page.about'],
		[{ reloadFailed: true }, 'trouble.save'],
		[{ llm: false, mcp: false }, 'start'],
		[{ models: 0 }, 'models.add'],
		[{ logCount: 0 }, 'playground.try'],
		[{ keys: 0 }, 'keys.create'],
		[{ keyMode: 'optional' }, 'keys.require'],
		[{ keyMode: null }, 'keys.require'],
		[{ keyMode: undefined, guardrails: false }, 'guardrails.add'],
		[{ models: null, logCount: 0 }, 'client.connect'],
		[{ guardrails: false }, 'guardrails.add'],
		[{ logStore: false, logCount: null }, 'logs.enable'],
		[{ mcpServers: 0 }, 'mcp.add'],
		[{ mcpPolicies: 0 }, 'mcp.policies'],
		[{}, 'status']
	];
	for (const [patch, id] of ladder) {
		assert.equal(nextStep(registry, ctx(patch)), id, JSON.stringify(patch));
		assert.equal(resolveReply('next', registry, ctx(patch)).variant, `rule-${id}`);
	}
	assert.match(
		blocksText(resolveReply('next', registry, ctx({ keys: 0 })).blocks),
		/3 models but no keys/
	);
});

test('unknown counts never read as zero', () => {
	for (const intent of registry.intents) {
		const text = blocksText(resolveReply(intent.id, registry, unknownCounts).blocks);
		assert.doesNotMatch(text, /\b(0|null|undefined|NaN)\b/, intent.id);
	}
});

test('a reply that edits config notes read-only mode first', () => {
	const reply = resolveReply('models.add', registry, ctx({ readOnly: true, models: 0 }));
	assert.equal(reply.blocks[0].type, 'status');
	assert.match(blocksText(reply.blocks), /This UI is read-only/);
	assert.doesNotMatch(
		blocksText(resolveReply('models.add', registry, ctx({ models: 0 })).blocks),
		/read-only/
	);
	// A next step that changes nothing skips the note.
	const next = (patch: Partial<AssistantContext>) =>
		blocksText(resolveReply('next', registry, ctx({ readOnly: true, ...patch })).blocks);
	assert.match(next({ models: 0 }), /This UI is read-only/);
	assert.doesNotMatch(next({ logCount: 0 }), /read-only/);
	assert.doesNotMatch(next({}), /read-only/);
});

test('a link to an area that is off opens its set up page', () => {
	const { links } = resolveLinks(registry, ['models'], ctx({ llm: false }));
	assert.deepEqual(
		links.map(link => [link.to, link.label]),
		[['/llm/get-started', 'Set up LLM']]
	);
	assert.deepEqual(resolveLinks(registry, ['keys'], ctx({ dump: true })).links, []);
	assert.equal(resolveLinks(registry, ['models'], ctx({ dump: true })).links[0].to, '/llm/models');
});

test('suggestions lead with the live next step', () => {
	const list = suggestions(registry, ctx({ keys: 0, path: '/llm/models' }), {
		intent: 'models.add',
		followUps: ['playground.try', 'keys.create', 'models.failover']
	});
	assert.deepEqual(list, ['keys.create', 'playground.try', 'models.failover', 'page.about']);
	const greeting = resolveReply('greeting', registry, ctx({ dump: true }));
	assert.ok(!suggestions(registry, ctx({ dump: true }), greeting).includes('models.add'));
});

// The docs paths checked on agentgateway.dev.
const verifiedDocs = new Set([
	'quickstart/',
	'quickstart/llm/',
	'quickstart/mcp/',
	'quickstart/non-agentic-http/',
	'about/introduction/',
	'llm/about/',
	'llm/providers/',
	'llm/virtual-models/',
	'llm/playground/',
	'llm/observability/',
	'llm/configuration-modes/',
	'llm/prompt-guards/overview/',
	'llm/prompt-guards/regex/',
	'llm/prompt-guards/moderation/',
	'llm/cost-controls/',
	'llm/cost-controls/virtual-keys/',
	'llm/cost-controls/costs/',
	'llm/cost-controls/dashboard/',
	'llm/cost-controls/budget-limits/',
	'llm/cost-controls/budget-limits/per-key/',
	'mcp/about/',
	'mcp/connect/',
	'mcp/mcp-authz/',
	'configuration/security/authentication/apikey-authn/',
	'configuration/security/authentication/oidc/',
	'configuration/security/authentication/jwt-authn/',
	'configuration/security/cors/',
	'configuration/resiliency/rate-limits/',
	'configuration/overview/',
	'configuration/gateways/',
	'configuration/routes/',
	'configuration/listeners/',
	'configuration/backends/',
	'observability/access-logs/view/',
	'observability/metrics/overview/',
	'observability/traces/setup/',
	'setup/ui/launch-ui/'
]);

function allReplies(reg: Registry) {
	return reg.intents.flatMap(intent =>
		variety.map(context => resolveReply(intent.id, reg, context, { near: ['topics'] }))
	);
}

function checkCatalogue(reg: Registry, docsOk: (path: string) => boolean) {
	const ids = new Set(reg.intents.map(intent => intent.id));
	for (const reply of allReplies(reg)) {
		for (const id of reply.followUps) assert.ok(ids.has(id), `follow-up ${id} in ${reply.intent}`);
		for (const block of reply.blocks) {
			if (block.type === 'choices') {
				for (const id of block.intents) assert.ok(ids.has(id), `choice ${id} in ${reply.intent}`);
			}
			if (block.type === 'links') {
				for (const key of block.to)
					assert.ok(reg.destinations[key], `page ${key} in ${reply.intent}`);
				if (block.docs) assert.ok(docsOk(block.docs), `docs ${block.docs} in ${reply.intent}`);
			}
			if (block.type === 'checklist') {
				for (const key of block.items) assert.ok(reg.checks[key], `check ${key}`);
			}
			if (block.type === 'stats') for (const key of block.items) assert.ok(reg.stats[key], key);
			if (block.type === 'diagram') assert.ok(reg.diagrams[block.name], block.name);
		}
		assert.deepEqual(JSON.parse(JSON.stringify(reply.blocks)), reply.blocks);
	}
	for (const intent of reg.intents) {
		for (const variant of intent.variants) {
			if (Array.isArray(variant.followUps)) {
				for (const id of variant.followUps) assert.ok(ids.has(id), `${intent.id} follow-up ${id}`);
			}
		}
	}
	for (const page of reg.pages) for (const id of page.followUps) assert.ok(ids.has(id), id);
	for (const rule of reg.nextSteps) assert.ok(ids.has(rule.intent), rule.intent);
	for (const check of Object.values(reg.checks)) assert.ok(reg.destinations[check.to], check.to);
	for (const stat of Object.values(reg.stats)) assert.ok(reg.destinations[stat.to], stat.to);
}

test('every reference in the catalogue exists', () => {
	checkCatalogue(
		registry,
		path =>
			path === 'reference/cel/' ||
			(path.startsWith('documentation/') && verifiedDocs.has(path.slice('documentation/'.length)))
	);
});

test('copy is plain', () => {
	const strings = [
		...registry.intents.flatMap(intent => [intent.title, ...intent.phrases]),
		...Object.values(registry.destinations).map(dest => dest.label),
		...Object.values(registry.checks).map(check => check.label),
		...Object.values(registry.stats).map(stat => stat.label),
		...Object.values(registry.diagrams).flatMap(item => item.nodes.map(node => node.label)),
		...registry.pages.flatMap(page => variety.map(context => page.text(context))),
		...allReplies(registry).map(reply => blocksText(reply.blocks))
	];
	for (const value of strings) {
		// An em dash, or the word the copy rules ban.
		assert.doesNotMatch(value, /—|\bexamples?\b/i, value);
		assert.doesNotMatch(
			value,
			new RegExp(['so', 'lo|enter', 'prise|ka', 'gent'].join(''), 'i'),
			value
		);
	}
});

// #endregion

// #region Storage

const messages: StoredMessage[] = [
	{ id: 'm1', role: 'user', text: 'add a model', at: 1 },
	{
		id: 'm2',
		role: 'assistant',
		intent: 'models.add',
		variant: 'no-models',
		blocks: [{ type: 'text', text: 'You have no models yet.' }],
		followUps: ['playground.try'],
		at: 2
	}
];
const chat: StoredChat = { v: 1, open: true, user: 'ada', messages };

test('a saved chat loads back the same', () => {
	assert.deepEqual(parseChat(serializeChat(chat)), chat);
});

test('a bad stored chat loads as empty', () => {
	const empty = parseChat(null);
	assert.deepEqual(parseChat('{not json'), empty);
	assert.deepEqual(parseChat(JSON.stringify({ ...chat, v: 2 })), empty);
	const badBlocks = [
		{ type: 'video' },
		{ type: 'text' },
		{ type: 'steps', items: 'one' },
		{ type: 'checklist', items: [1] },
		{ type: 'stats' },
		{ type: 'links', to: 'keys' },
		{ type: 'choices', intents: null },
		{ type: 'diagram', name: 3 },
		{ type: 'status', state: 'fine', title: 'Hi' },
		{ type: 'status', state: 'ok' }
	];
	for (const block of badBlocks) {
		const message = { ...messages[1], blocks: [block] };
		assert.deepEqual(
			parseChat(JSON.stringify({ ...chat, messages: [message] })),
			empty,
			JSON.stringify(block)
		);
	}
});

test('the oldest messages go past the cap', () => {
	const many = Array.from({ length: messageCap + 5 }, (_, index) => ({
		id: `m${index}`,
		role: 'user' as const,
		text: `${index}`,
		at: index
	}));
	const loaded = parseChat(serializeChat({ ...chat, messages: many }));
	assert.equal(loaded.messages.length, messageCap);
	assert.equal(loaded.messages[0].id, 'm5');
});

test('another user does not see the messages', () => {
	assert.deepEqual(chatForUser(chat, 'ada').messages, messages);
	assert.deepEqual(chatForUser(chat, 'bob').messages, []);
	assert.deepEqual(chatForUser(chat, null).messages, []);
});

// #endregion

// #region Extension

const extension: AssistantExtension = {
	productName: 'Gateway Plus',
	docsUrl: path => `https://docs.test/${path}`,
	intents: [
		{
			id: 'teams.about',
			area: 'keys',
			title: 'How do teams work?',
			phrases: ['team', 'teams'],
			variants: [
				{
					id: 'about',
					blocks: () => [{ type: 'links', to: ['budgets'] }],
					followUps: ['keys.create']
				}
			]
		},
		{
			id: 'keys.lost',
			area: 'keys',
			title: 'I lost a key',
			phrases: ['lost key'],
			variants: [{ id: 'replaced', blocks: () => [], followUps: [] }]
		}
	],
	variants: {
		'keys.create': [
			{ id: 'team', when: c => c.keys === 0, blocks: () => [], followUps: ['teams.about'] }
		]
	},
	followUps: { 'mcp.add': ['teams.about'] },
	destinations: { budgets: { to: '/llm/budgets', label: 'Budgets', icon: 'Coins', area: 'llm' } },
	nextSteps: [{ when: c => c.ext.groups === 0, intent: 'teams.about' }],
	canVisit: to => to !== '/llm/budgets'
};
const extended = buildRegistry(assistantCatalogue, extension);

test('docs links skip the docs site redirect', () => {
	assert.equal(registry.docsUrl('llm/about/'), `${docsBase}documentation/llm/about/`);
	assert.equal(registry.docsUrl('reference/cel/'), `${docsBase}reference/cel/`);
	assert.equal(extended.docsUrl('quickstart/'), 'https://docs.test/documentation/quickstart/');
});

test('an extension adds and replaces intents', () => {
	assert.deepEqual(matchIntent('How do teams work?', extended, ctx()), {
		kind: 'match',
		id: 'teams.about'
	});
	assert.equal(resolveReply('keys.lost', extended, ctx()).variant, 'replaced');
	assert.equal(resolveReply('greeting', extended, ctx()).blocks[0].type, 'text');
	assert.match(blocksText(resolveReply('greeting', extended, ctx()).blocks), /Gateway Plus guide/);
});

test('extension variants and next steps come first', () => {
	assert.equal(resolveReply('keys.create', extended, ctx({ keys: 0 })).variant, 'team');
	assert.ok(resolveReply('mcp.add', extended, ctx()).followUps.includes('teams.about'));
	assert.equal(nextStep(extended, ctx({ ext: { groups: 0 } })), 'teams.about');
	assert.equal(nextStep(extended, ctx({ ext: { groups: 1 } })), 'status');
	assert.equal(nextStep(extended, ctx({ ext: { groups: 0 }, models: 0 })), 'models.add');
});

test('an extension next step can go ahead of a built-in one', () => {
	const rule = { when: () => true, intent: 'docs' };
	const intents = (ext: AssistantExtension) =>
		buildRegistry(assistantCatalogue, ext).nextSteps.map(item => item.intent);
	const ahead = intents({ nextSteps: [{ ...rule, before: 'models.add' }] });
	assert.equal(ahead.indexOf('docs'), ahead.indexOf('models.add') - 1);
	const unknown = intents({ nextSteps: [{ ...rule, before: 'nope' }] });
	assert.deepEqual(unknown.slice(-2), ['docs', 'status']);
	assert.equal(
		nextStep(
			buildRegistry(assistantCatalogue, { nextSteps: [{ ...rule, before: 'models.add' }] }),
			ctx({ models: 0 })
		),
		'docs'
	);
});

test('a page the role cannot open is dropped', () => {
	assert.deepEqual(resolveLinks(extended, ['budgets'], ctx()), { links: [], deniedAll: true });
	const mixed = resolveLinks(extended, ['budgets', 'keys'], ctx());
	assert.equal(mixed.deniedAll, false);
	assert.deepEqual(
		mixed.links.map(link => link.to),
		['/llm/keys']
	);
});

test('the extended catalogue passes the same checks', () => {
	checkCatalogue(extended, () => true);
});

// #endregion
