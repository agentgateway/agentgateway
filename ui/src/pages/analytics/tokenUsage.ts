import type { AnalyticsTotals } from '@/types';

/**
 * Token counts from an analytics summary. Older gateways leave out the cache and reasoning
 * fields, so every field is optional and read as zero when missing.
 */
export type AnalyticsTokenCounts = Partial<
	Pick<
		AnalyticsTotals,
		| 'requests'
		| 'inputTokens'
		| 'outputTokens'
		| 'cacheReadTokens'
		| 'cacheWriteTokens'
		| 'reasoningTokens'
		| 'cost'
	>
>;

export type AnalyticsTokenUsage = {
	requests: number;
	/** All input tokens, cached or not. */
	input: number;
	/** Input tokens that were neither read from nor written to the prompt cache. */
	uncachedInput: number;
	cacheRead: number;
	cacheWrite: number;
	/** All output tokens, reasoning included. */
	output: number;
	reasoning: number;
	cost: number;
};

export const emptyAnalyticsTokenUsage: AnalyticsTokenUsage = {
	requests: 0,
	input: 0,
	uncachedInput: 0,
	cacheRead: 0,
	cacheWrite: 0,
	output: 0,
	reasoning: 0,
	cost: 0
};

/**
 * Adds up token counts. Cache tokens are part of the input tokens and reasoning tokens are part
 * of the output tokens, so each record is clamped on its own: a provider that reports more cache
 * tokens than input tokens cannot make the uncached input negative.
 */
export function sumAnalyticsTokenUsage(records: AnalyticsTokenCounts[]): AnalyticsTokenUsage {
	const total = { ...emptyAnalyticsTokenUsage };
	for (const record of records) {
		const input = nonNegative(record.inputTokens);
		const cacheRead = Math.min(nonNegative(record.cacheReadTokens), input);
		const cacheWrite = Math.min(nonNegative(record.cacheWriteTokens), input - cacheRead);
		const output = nonNegative(record.outputTokens);
		total.requests += nonNegative(record.requests);
		total.input += input;
		total.cacheRead += cacheRead;
		total.cacheWrite += cacheWrite;
		total.uncachedInput += input - cacheRead - cacheWrite;
		total.output += output;
		total.reasoning += Math.min(nonNegative(record.reasoningTokens), output);
		total.cost += nonNegative(record.cost);
	}
	return total;
}

/** Share of input tokens read from the prompt cache, or null when there is no input. */
export function cacheHitRate(usage: AnalyticsTokenUsage) {
	return usage.input > 0 ? usage.cacheRead / usage.input : null;
}

export function formatCacheHitRate(usage: AnalyticsTokenUsage) {
	const rate = cacheHitRate(usage);
	return rate == null ? '—' : `${Math.round(rate * 100)}%`;
}

/**
 * Widths for a bar of input and output tokens, as percentages of all tokens. Segments with no
 * tokens are left out.
 */
export function tokenUsageSegments(usage: AnalyticsTokenUsage) {
	const total = usage.input + usage.output;
	if (total <= 0) return [];
	const segments = [
		{ key: 'input', label: 'Uncached input', tokens: usage.uncachedInput },
		{ key: 'cache-read', label: 'Cache read', tokens: usage.cacheRead },
		{ key: 'cache-write', label: 'Cache write', tokens: usage.cacheWrite },
		{ key: 'output', label: 'Output', tokens: usage.output - usage.reasoning },
		{ key: 'reasoning', label: 'Reasoning', tokens: usage.reasoning }
	] as const;
	return segments
		.filter(segment => segment.tokens > 0)
		.map(segment => ({ ...segment, percent: (segment.tokens / total) * 100 }));
}

function nonNegative(value: number | null | undefined) {
	return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}
