import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	formatUsd,
	formatUsdTick,
	usdAxisTicks,
	usdFractionDigits
} from '#pages/analytics/formatUsd.ts';

test('formatUsd shows cents from one dollar up', () => {
	assert.equal(formatUsd(1), '$1.00');
	assert.equal(formatUsd(0.996), '$1.00');
	assert.equal(formatUsd(12.345), '$12.35');
	assert.equal(formatUsd(1234.5), '$1,234.50');
});

test('formatUsd keeps two significant digits below one dollar', () => {
	assert.equal(formatUsd(0.5), '$0.50');
	assert.equal(formatUsd(0.12), '$0.12');
	assert.equal(formatUsd(0.0576), '$0.058');
	assert.equal(formatUsd(0.0149), '$0.015');
	assert.equal(formatUsd(0.01), '$0.010');
	assert.equal(formatUsd(0.0099), '$0.0099');
	assert.equal(formatUsd(0.005), '$0.0050');
	assert.equal(formatUsd(0.0050001), '$0.0050');
	assert.equal(formatUsd(0.00005), '$0.000050');
	assert.equal(formatUsd(0.000053), '$0.000053');
	assert.equal(formatUsd(0.000996), '$0.0010');
	assert.equal(formatUsd(0.00996), '$0.010');
	assert.equal(formatUsd(0.000081), '$0.000081');
	assert.equal(formatUsd(0.0000764), '$0.000076');
	assert.equal(formatUsd(6e-7), '$0.00000060');
});

test('formatUsd handles zero, negatives and non-finite values', () => {
	assert.equal(formatUsd(0), '$0.00');
	assert.equal(formatUsd(Number.NaN), 'n/a');
	assert.equal(formatUsd(Number.POSITIVE_INFINITY), 'n/a');
	assert.equal(formatUsd(Number.NEGATIVE_INFINITY, 4), 'n/a');
	assert.equal(formatUsd(-0.25), '-$0.25');
	assert.equal(formatUsd(-0.00042), '-$0.00042');
});

test('formatUsd shows real digits up to a minimum number of fraction digits', () => {
	assert.equal(formatUsd(0.5, 6), '$0.500000');
	assert.equal(formatUsd(0, 4), '$0.0000');
	assert.equal(formatUsd(0.000081, 2), '$0.000081');
	assert.equal(formatUsd(0.0123, 4), '$0.0123');
	assert.equal(formatUsd(12.345678, 4), '$12.3457');
	assert.equal(formatUsd(0.0000812345, 8), '$0.00008123');
});

test('usdFractionDigits counts the digits formatUsd prints', () => {
	assert.equal(usdFractionDigits(0.5), 2);
	assert.equal(usdFractionDigits(0.000081), 6);
	assert.equal(usdFractionDigits(0), 2);
	assert.equal(usdFractionDigits(Number.NaN), 0);
});

test('usdAxisTicks gives one digit count for every tick', () => {
	assert.deepEqual(usdAxisTicks(0.03), { ticks: [0, 0.01, 0.02, 0.03], fractionDigits: 2 });
	assert.deepEqual(usdAxisTicks(0.031), {
		ticks: [0, 0.01, 0.02, 0.03, 0.04],
		fractionDigits: 2
	});
	assert.deepEqual(usdAxisTicks(0.009), {
		ticks: [0, 0.0025, 0.005, 0.0075, 0.01],
		fractionDigits: 4
	});
	assert.deepEqual(usdAxisTicks(37), { ticks: [0, 10, 20, 30, 40], fractionDigits: 0 });
	assert.deepEqual(usdAxisTicks(0), { ticks: [0, 1], fractionDigits: 0 });
	assert.deepEqual(
		usdAxisTicks(0.009).ticks.map(tick => formatUsdTick(tick, 4)),
		['$0.0000', '$0.0025', '$0.0050', '$0.0075', '$0.0100']
	);
	assert.equal(formatUsdTick(1000, 0), '$1,000');
});
