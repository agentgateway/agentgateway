import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	type FlowConfig,
	flowComplete,
	flowProgress,
	flowStages,
	flows,
	shownFlows,
	suggestedFlows
} from '#flows.ts';

const empty: FlowConfig = {
	models: 0,
	modelPolicies: 0,
	apiKeys: 0,
	taggedKeys: 0,
	budgetKeys: 0,
	modelLimitedKeys: 0,
	llmPolicies: [],
	mcpServers: 0,
	mcpPolicies: 0,
	routes: 0,
	frontendPolicies: []
};
const flow = (id: string) => {
	const found = flows.find(flow => flow.id === id);
	assert.ok(found);
	return found;
};

test('every goal belongs to a stage and has unique step labels', () => {
	const stages = new Set(flowStages.map(stage => stage.id));
	for (const item of flows) {
		assert.ok(stages.has(item.stage), item.id);
		assert.equal(new Set(item.steps.map(step => step.label)).size, item.steps.length, item.id);
	}
	assert.equal(new Set(flows.map(item => item.id)).size, flows.length);
});

test('a goal starts at its first step', () => {
	assert.deepEqual(flowProgress(flow('model'), empty, []), {
		done: [false, false, false],
		next: 0
	});
	assert.equal(flowProgress(flow('model'), undefined, []).next, 0);
});

test('config steps are done from the live config', () => {
	const config = { ...empty, models: 1 };
	assert.deepEqual(flowProgress(flow('model'), config, []).done, [true, false, false]);
	const secure = flowProgress(flow('secure'), { ...config, llmPolicies: ['guardrails'] }, []);
	assert.equal(secure.next, 1);
	assert.equal(
		flowProgress(flow('secure'), { ...empty, apiKeys: 2, llmPolicies: ['localRateLimit'] }, [])
			.next,
		0
	);
	assert.equal(flowProgress(flow('identity'), { ...empty, llmPolicies: ['jwtAuth'] }, []).next, 1);
	assert.equal(flowProgress(flow('teams'), { ...empty, taggedKeys: 1, budgetKeys: 1 }, []).next, 2);
	assert.equal(
		flowProgress(flow('debug'), { ...empty, frontendPolicies: ['tracing'] }, []).next,
		1
	);
});

test('pages without config are done once visited', () => {
	const config = { ...empty, models: 1 };
	assert.equal(flowProgress(flow('model'), config, ['/llm/playground']).next, 2);
	assert.equal(flowProgress(flow('model'), config, ['/llm/playground', '/llm/logs']).next, -1);
	assert.equal(flowProgress(flow('traffic'), { ...empty, routes: 1 }, []).next, -1);
	// A kind the user can't read falls back to the visit.
	assert.equal(flowProgress(flow('traffic'), { ...empty, routes: undefined }, []).next, 0);
	assert.equal(
		flowProgress(flow('traffic'), { ...empty, routes: undefined }, ['/traffic/routes']).next,
		-1
	);
});

test('a re-run goal keeps its done steps', () => {
	const config = { ...empty, mcpServers: 1, mcpPolicies: 1 };
	assert.deepEqual(flowProgress(flow('mcp'), config, []), { done: [true, true, false], next: 2 });
});

test('a goal is complete from the config, and from a finished walk for page visits', () => {
	assert.equal(flowComplete(flow('traffic'), { ...empty, routes: 1 }, false), true);
	assert.equal(flowComplete(flow('model'), { ...empty, models: 1 }, false), false);
	assert.equal(flowComplete(flow('model'), { ...empty, models: 1 }, true), true);
	// A finished goal whose config was removed is open again.
	assert.equal(flowComplete(flow('model'), empty, true), false);
	assert.equal(flowComplete(flow('traffic'), undefined, true), false);
});

test('suggestions skip complete goals and keep stage order', () => {
	const suggested = suggestedFlows({ ...empty, routes: 1, models: 1 }, ['model'], 'secure');
	const ids = suggested.map(item => item.id);
	assert.ok(!ids.includes('traffic'));
	assert.ok(!ids.includes('model'));
	assert.ok(!ids.includes('secure'));
	assert.equal(ids[0], 'identity');
	const order = flowStages.map(stage => stage.id);
	const stageIndexes = suggested.map(item => order.indexOf(item.stage));
	assert.deepEqual(
		stageIndexes,
		[...stageIndexes].sort((a, b) => a - b)
	);
});

test('an unreadable check on a shared page needs the config, not a visit', () => {
	const hidden = {
		...empty,
		taggedKeys: undefined,
		budgetKeys: undefined,
		modelLimitedKeys: undefined
	};
	assert.equal(flowProgress(flow('teams'), hidden, ['/llm/keys']).next, 0);
	// Default policies ignore API keys and CORS, which other steps add.
	assert.equal(
		flowProgress(flow('overrides'), { ...empty, llmPolicies: ['apiKey', 'cors'] }, []).next,
		0
	);
	assert.equal(
		flowProgress(flow('overrides'), { ...empty, llmPolicies: ['localRateLimit'] }, []).next,
		1
	);
});

test('budget goals need a database', () => {
	const ids = (database?: boolean) => shownFlows({ ...empty, database }).map(item => item.id);
	assert.ok(!ids(false).includes('teams'));
	assert.ok(!ids(false).includes('monitor'));
	assert.ok(ids(true).includes('teams'));
	assert.ok(ids(undefined).includes('monitor'));
	assert.ok(!suggestedFlows({ ...empty, database: false }, []).some(item => item.id === 'teams'));
});

test('goals whose shared-page checks are unreadable are hidden', () => {
	const ids = shownFlows({ ...empty, taggedKeys: undefined, budgetKeys: undefined }).map(
		item => item.id
	);
	assert.ok(!ids.includes('teams'));
	assert.ok(ids.includes('users'));
	assert.ok(shownFlows(undefined, false).every(item => !item.needsDatabase));
});
