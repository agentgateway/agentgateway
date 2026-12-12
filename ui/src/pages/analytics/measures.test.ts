import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	addMeasureTotals,
	emptyMeasureTotals,
	formatDecodeRate,
	formatDurationMs,
	isAnalyticsMeasure,
	isAverageMeasure,
	measureValue
} from '#pages/analytics/measures.ts';

test('sums token, cost and request measures', () => {
	const totals = emptyMeasureTotals();
	addMeasureTotals(
		totals,
		{ requests: 2, totalTokens: 300, inputTokens: 200, outputTokens: 100 },
		0.5
	);
	addMeasureTotals(
		totals,
		{ requests: 1, totalTokens: 50, inputTokens: 40, outputTokens: 10 },
		0.25
	);
	assert.equal(measureValue(totals, 'requests'), 3);
	assert.equal(measureValue(totals, 'tokens'), 350);
	assert.equal(measureValue(totals, 'inputTokens'), 240);
	assert.equal(measureValue(totals, 'outputTokens'), 110);
	assert.equal(measureValue(totals, 'cost'), 0.75);
});

test('weights averages by their counts when records are merged', () => {
	const totals = emptyMeasureTotals();
	// One request at 100 ms and three at 500 ms average to 400 ms, not (100 + 500) / 2.
	addMeasureTotals(totals, { ttftRequests: 1, ttftMs: 100 }, 0);
	addMeasureTotals(totals, { ttftRequests: 3, ttftMs: 1500 }, 0);
	assert.equal(measureValue(totals, 'ttft'), 400);
	// 100 tokens in 1 s and 900 tokens in 4 s decode at 200 tok/s overall.
	addMeasureTotals(totals, { generationTokens: 100, generationMs: 1000 }, 0);
	addMeasureTotals(totals, { generationTokens: 900, generationMs: 4000 }, 0);
	assert.equal(measureValue(totals, 'decodeRate'), 200);
});

test('has no average without timing data', () => {
	const totals = addMeasureTotals(emptyMeasureTotals(), { requests: 4, totalTokens: 10 }, 0);
	assert.equal(measureValue(totals, 'ttft'), null);
	assert.equal(measureValue(totals, 'decodeRate'), null);
});

test('reads missing and invalid fields as zero', () => {
	const totals = addMeasureTotals(
		emptyMeasureTotals(),
		{ inputTokens: Number.NaN, outputTokens: undefined, ttftMs: Number.POSITIVE_INFINITY },
		0
	);
	assert.equal(measureValue(totals, 'inputTokens'), 0);
	assert.equal(measureValue(totals, 'outputTokens'), 0);
	assert.equal(totals.ttftMs, 0);
});

test('recognises measures and which are averages', () => {
	assert.equal(isAnalyticsMeasure('decodeRate'), true);
	assert.equal(isAnalyticsMeasure('latency'), false);
	assert.equal(isAnalyticsMeasure(null), false);
	assert.equal(isAverageMeasure('ttft'), true);
	assert.equal(isAverageMeasure('inputTokens'), false);
});

test('formats durations and decode rates', () => {
	assert.equal(formatDurationMs(420.4), '420 ms');
	assert.equal(formatDurationMs(1234), '1.23 s');
	assert.equal(formatDurationMs(12_345), '12.3 s');
	assert.equal(formatDecodeRate(42.26), '42.3 tok/s');
	assert.equal(formatDecodeRate(150.4), '150 tok/s');
});
