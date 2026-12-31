import type { AnalyticsTotals } from '@/types';

export type AnalyticsMeasure =
	| 'tokens'
	| 'inputTokens'
	| 'outputTokens'
	| 'cost'
	| 'requests'
	| 'ttft'
	| 'decodeRate';

export const ANALYTICS_MEASURES: Array<{ value: AnalyticsMeasure; label: string }> = [
	{ value: 'tokens', label: 'Tokens' },
	{ value: 'inputTokens', label: 'Input tokens' },
	{ value: 'outputTokens', label: 'Output tokens' },
	{ value: 'cost', label: 'Cost' },
	{ value: 'requests', label: 'Requests' },
	{ value: 'ttft', label: 'Time to first token' },
	{ value: 'decodeRate', label: 'Decode speed' }
];

export function isAnalyticsMeasure(value: string | null | undefined): value is AnalyticsMeasure {
	return ANALYTICS_MEASURES.some(item => item.value === value);
}

export function analyticsMeasureLabel(measure: AnalyticsMeasure) {
	return ANALYTICS_MEASURES.find(item => item.value === measure)?.label ?? 'Tokens';
}

/** Averages cannot be stacked or summed across series; sums can. */
export function isAverageMeasure(measure: AnalyticsMeasure) {
	return measure === 'ttft' || measure === 'decodeRate';
}

/**
 * The parts of AnalyticsTotals a measure is computed from. Averages keep their numerator and
 * denominator, so several buckets or groups can be merged before dividing.
 */
export type MeasureTotals = {
	requests: number;
	tokens: number;
	inputTokens: number;
	outputTokens: number;
	cost: number;
	ttftMs: number;
	ttftRequests: number;
	generationTokens: number;
	generationMs: number;
};

export function emptyMeasureTotals(): MeasureTotals {
	return {
		requests: 0,
		tokens: 0,
		inputTokens: 0,
		outputTokens: 0,
		cost: 0,
		ttftMs: 0,
		ttftRequests: 0,
		generationTokens: 0,
		generationMs: 0
	};
}

export function addMeasureTotals(
	target: MeasureTotals,
	record: Partial<AnalyticsTotals>,
	cost: number
) {
	target.requests += finite(record.requests);
	target.tokens += finite(record.totalTokens);
	target.inputTokens += finite(record.inputTokens);
	target.outputTokens += finite(record.outputTokens);
	target.cost += cost;
	target.ttftMs += finite(record.ttftMs);
	target.ttftRequests += finite(record.ttftRequests);
	target.generationTokens += finite(record.generationTokens);
	target.generationMs += finite(record.generationMs);
	return target;
}

/** The measure's value, or null when an average has no requests to average over. */
export function measureValue(totals: MeasureTotals, measure: AnalyticsMeasure): number | null {
	switch (measure) {
		case 'requests':
			return totals.requests;
		case 'cost':
			return totals.cost;
		case 'inputTokens':
			return totals.inputTokens;
		case 'outputTokens':
			return totals.outputTokens;
		case 'ttft':
			return totals.ttftRequests > 0 ? totals.ttftMs / totals.ttftRequests : null;
		case 'decodeRate':
			return totals.generationMs > 0
				? (totals.generationTokens * 1000) / totals.generationMs
				: null;
		default:
			return totals.tokens;
	}
}

export function formatDurationMs(ms: number) {
	if (ms < 1000) return `${Math.round(ms)} ms`;
	return `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)} s`;
}

export function formatDecodeRate(tokensPerSecond: number) {
	return `${tokensPerSecond.toFixed(tokensPerSecond < 100 ? 1 : 0)} tok/s`;
}

function finite(value: number | null | undefined) {
	return typeof value === 'number' && Number.isFinite(value) ? value : 0;
}
