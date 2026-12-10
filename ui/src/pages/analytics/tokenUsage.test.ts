import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	cacheHitRate,
	emptyAnalyticsTokenUsage,
	formatCacheHitRate,
	sumAnalyticsTokenUsage,
	tokenUsageSegments
} from '#pages/analytics/tokenUsage.ts';

test('splits input into uncached and cached tokens', () => {
	const usage = sumAnalyticsTokenUsage([
		{
			requests: 3,
			inputTokens: 1000,
			outputTokens: 200,
			cacheReadTokens: 600,
			cacheWriteTokens: 100,
			reasoningTokens: 50,
			cost: 0.02
		},
		{ requests: 2, inputTokens: 500, outputTokens: 100, cost: 0.01 }
	]);
	assert.deepEqual(usage, {
		requests: 5,
		input: 1500,
		uncachedInput: 800,
		cacheRead: 600,
		cacheWrite: 100,
		output: 300,
		reasoning: 50,
		cost: 0.03
	});
	assert.equal(cacheHitRate(usage), 0.4);
	assert.equal(formatCacheHitRate(usage), '40%');
});

test('reads missing fields from older gateways as zero', () => {
	const usage = sumAnalyticsTokenUsage([{ inputTokens: 120, outputTokens: 220, requests: 7 }]);
	assert.equal(usage.uncachedInput, 120);
	assert.equal(usage.cacheRead, 0);
	assert.equal(usage.cacheWrite, 0);
	assert.equal(usage.reasoning, 0);
	assert.equal(usage.cost, 0);
});

test('never reports more cached tokens than input tokens', () => {
	const usage = sumAnalyticsTokenUsage([
		{ inputTokens: 100, cacheReadTokens: 80, cacheWriteTokens: 50, outputTokens: 10 },
		{ inputTokens: 10, outputTokens: 5, reasoningTokens: 9 }
	]);
	assert.equal(usage.cacheRead, 80);
	assert.equal(usage.cacheWrite, 20);
	assert.equal(usage.uncachedInput, 10);
	assert.equal(usage.reasoning, 5);
});

test('has no cache hit rate without input', () => {
	assert.equal(cacheHitRate(emptyAnalyticsTokenUsage), null);
	assert.equal(formatCacheHitRate(emptyAnalyticsTokenUsage), '—');
	assert.deepEqual(tokenUsageSegments(emptyAnalyticsTokenUsage), []);
});

test('builds bar segments that add up to all tokens', () => {
	const segments = tokenUsageSegments(
		sumAnalyticsTokenUsage([
			{
				inputTokens: 600,
				cacheReadTokens: 300,
				outputTokens: 400,
				reasoningTokens: 100
			}
		])
	);
	assert.deepEqual(
		segments.map(segment => [segment.key, segment.tokens, segment.percent]),
		[
			['input', 300, 30],
			['cache-read', 300, 30],
			['output', 300, 30],
			['reasoning', 100, 10]
		]
	);
});
