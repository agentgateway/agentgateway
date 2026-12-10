import assert from 'node:assert/strict';
import { test } from 'node:test';

import { type FlowConfig, flowProgress, flows } from '#flows.ts';

const empty: FlowConfig = {
	models: 0,
	apiKeys: 0,
	llmPolicies: [],
	mcpServers: 0,
	mcpPolicies: 0,
	routes: 0
};
const flow = (id: string) => {
	const found = flows.find(flow => flow.id === id);
	assert.ok(found);
	return found;
};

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
