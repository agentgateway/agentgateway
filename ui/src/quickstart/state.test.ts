import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	appendChat,
	canonicalJson,
	emptyState,
	flowProgress,
	isEdited,
	moveTo,
	parseState,
	resolveStep
} from '#quickstart/state.ts';

test('the URL step clamps to the furthest step reached', () => {
	let state = moveTo(emptyState(), 'llm', 'model');
	state = moveTo(state, 'llm', 'chat');
	assert.equal(resolveStep(state, 'llm', 'logs'), 'chat');
	assert.equal(resolveStep(state, 'llm', 'model'), 'model');
	assert.equal(resolveStep(state, 'llm', 'unknown'), 'chat');
	assert.equal(resolveStep(emptyState(), 'mcp'), 'server');
	// Going back keeps the furthest step.
	state = moveTo(state, 'llm', 'model');
	assert.equal(state.flows.llm?.furthest, 'chat');
});

test('progress reports the step and completion', () => {
	let state = emptyState();
	assert.equal(flowProgress(state, 'secure').status, 'new');
	state = moveTo(state, 'secure', 'guardrails');
	assert.deepEqual(flowProgress(state, 'secure'), { status: 'started', index: 1, total: 4 });
	state = moveTo(state, 'secure', 'summary');
	assert.equal(flowProgress(state, 'secure').status, 'done');
});

test('edited ignores field order and fields the server adds', () => {
	const snapshot = canonicalJson({ name: 'mock-chat', params: { model: 'm', baseUrl: 'u' } });
	const live = {
		params: { baseUrl: 'u', model: 'm' },
		name: 'mock-chat',
		metadata: { 'agentgateway.dev/id': 'x' }
	};
	assert.equal(isEdited(live, snapshot), false);
	assert.equal(isEdited({ ...live, params: { baseUrl: 'other', model: 'm' } }, snapshot), true);
	assert.equal(isEdited([{ maxTokens: 3 }], canonicalJson([{ maxTokens: 5 }])), true);
});

test('stored state survives bad input and keeps the last 20 messages', () => {
	assert.deepEqual(parseState('not json'), emptyState());
	assert.deepEqual(parseState('{"version":2}'), emptyState());
	const parsed = parseState('{"version":1,"upstream":{"llm":"provider"}}');
	assert.equal(parsed.upstream.llm, 'provider');
	assert.equal(parsed.upstream.mcp, 'demo');
	const many = Array.from({ length: 25 }, (_, i) => ({ role: 'user' as const, content: `${i}` }));
	assert.equal(appendChat(undefined, ...many).length, 20);
	assert.equal(appendChat(undefined, ...many)[0].content, '5');
});
