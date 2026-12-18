import type { AnalyticsGroup, AnalyticsSummaryRequest, LogEntry, SearchLogsRequest } from '@/types';

const examples = [
	[
		'demo-chat',
		'openai',
		'gpt-4o-mini',
		'Summarize the open support tickets.',
		'Three tickets are open. Two concern billing and one is a feature request.'
	],
	[
		'research',
		'anthropic',
		'claude-haiku-4-5',
		'Find the return policy.',
		'Unopened items can be returned within 30 days.'
	],
	[
		'support-assistant',
		'openai',
		'gpt-4o-mini',
		'What is the status of ticket 42?',
		'Ticket 42 is awaiting review by the support team.'
	]
];
const now = Date.now();
const logs: LogEntry[] = Array.from({ length: 540 }, (_, i) => {
	const [requestModel, providerName, responseModel, promptPreview, content] =
		examples[i % examples.length];
	// Dense recent history plus a day of earlier traffic for the longer chart ranges.
	const end = now - (i < 180 ? i * 20000 : 3600000 + (i - 180) * 230000);
	const durationMs = 235 + ((i * 71) % 840);
	const failed = i % 23 === 9;
	const inputTokens = 125 + ((i * 31) % 320),
		outputTokens = failed ? 0 : 45 + ((i * 17) % 138);
	return {
		id: `demo-${i}`,
		startedAt: new Date(end - durationMs).toISOString(),
		completedAt: new Date(end).toISOString(),
		durationMs,
		traceId: `demo-trace-${i}`,
		httpStatus: failed ? 429 : 200,
		error: failed ? 'Rate limit exceeded' : null,
		promptPreview,
		genAi: { requestModel, providerName, responseModel, operationName: 'chat' },
		usage: { inputTokens, outputTokens, totalTokens: inputTokens + outputTokens },
		cost: failed ? 0 : (inputTokens + outputTokens * 4) / 1000000,
		attributes: {
			'agentgateway.user': ['alex', 'sam', 'jordan'][Math.floor(i / 5) % 3],
			'agentgateway.group': i % 4 ? 'support' : 'platform',
			'user_agent.name': i % 5 ? 'Support console' : 'Knowledge search'
		},
		hasPayload: true,
		payload: {
			requestPrompt: [{ role: 'user', content: promptPreview }],
			responseCompletion: failed ? [] : [{ role: 'assistant', content }]
		}
	};
});

function dimensions(log: LogEntry) {
	return {
		provider: log.genAi.providerName,
		requestModel: log.genAi.requestModel,
		responseModel: log.genAi.responseModel,
		httpStatus: log.httpStatus,
		traceId: log.traceId,
		hasPayload: log.hasPayload,
		attributes: log.attributes
	};
}

function filtered({ filters, timeRange }: SearchLogsRequest) {
	return logs.filter(log => {
		const time = Date.parse(log.startedAt);
		if (timeRange?.from && time < Date.parse(timeRange.from)) return false;
		if (timeRange?.to && time > Date.parse(timeRange.to)) return false;
		return Object.entries(filters ?? {}).every(([key, value]) => {
			const actual = dimensions(log)[key as keyof ReturnType<typeof dimensions>];
			if (value == null) return true;
			if (key === 'attributes')
				return Object.entries(value).every(([k, v]) => {
					const entry = (actual as Record<string, unknown>)[k];
					return Array.isArray(v) ? v.includes(entry) : entry === v;
				});
			return Array.isArray(value) ? !value.length || value.includes(actual) : value === actual;
		});
	});
}

const filterOptions: Record<string, string[]> = {};
for (const log of logs) {
	const { provider, requestModel, responseModel, httpStatus } = dimensions(log);
	for (const [key, value] of Object.entries({
		provider,
		requestModel,
		responseModel,
		httpStatus,
		...(log.attributes as Record<string, string>)
	})) {
		const options = filterOptions[key] ?? [];
		if (!options.includes(String(value))) options.push(String(value));
		filterOptions[key] = options;
	}
}

function summary(request: AnalyticsSummaryRequest) {
	const to = request.timeRange?.to ?? new Date().toISOString();
	const from = request.timeRange?.from ?? new Date(Date.parse(to) - 3600000).toISOString();
	const bucketSeconds =
		request.bucketSeconds ||
		Math.max(
			1,
			Math.ceil((Date.parse(to) - Date.parse(from)) / 1000 / (request.bucketCount || 30))
		);
	const groups = new Map<string, AnalyticsGroup>();
	const buckets = new Map<string, AnalyticsGroup & { start: string }>();
	for (const log of filtered({ ...request, timeRange: { from, to } })) {
		const dims: Record<string, unknown> = dimensions(log);
		const group = Object.fromEntries(
			(request.groupBy ?? []).map(({ field, key }) => [
				key ?? field,
				key ? (dims.attributes as Record<string, string>)[key] : dims[field]
			])
		);
		const id = JSON.stringify(group);
		const start = new Date(
			Math.floor(Date.parse(log.startedAt) / 1000 / bucketSeconds) * bucketSeconds * 1000
		).toISOString();
		const zero = {
			group,
			requests: 0,
			errors: 0,
			inputTokens: 0,
			outputTokens: 0,
			totalTokens: 0,
			cost: 0,
			durationMs: 0,
			ttftRequests: 0,
			ttftMs: 0,
			maxTtftMs: 0,
			generationTokens: 0,
			generationMs: 0,
			cacheReadTokens: 0,
			cacheWriteTokens: 0,
			reasoningTokens: 0
		};
		const total = groups.get(id) ?? { ...zero };
		const bucket = buckets.get(start + id) ?? { ...zero, start };
		for (const row of [total, bucket]) {
			row.requests++;
			row.errors += log.error ? 1 : 0;
			row.durationMs += log.durationMs;
			row.cost = (row.cost ?? 0) + (log.cost ?? 0);
			for (const field of ['inputTokens', 'outputTokens', 'totalTokens'] as const)
				row[field] += log.usage[field] ?? 0;
			if (!log.error) {
				row.ttftRequests++;
				row.ttftMs += 120;
				row.maxTtftMs = 120;
				row.generationTokens += log.usage.outputTokens ?? 0;
				row.generationMs += log.durationMs - 120;
			}
		}
		groups.set(id, total);
		buckets.set(start + id, bucket);
	}
	return {
		timeRange: { from, to },
		filterOptions: filterOptions,
		bucketSeconds,
		groups: [...groups.values()],
		buckets: [...buckets.values()].reverse()
	};
}

export function demoActivity(path: string, body: string) {
	const request = JSON.parse(body || '{}');
	switch (path) {
		case '/api/logs/search': {
			const entries = filtered(request);
			const offset = Number(request.cursor ?? 0);
			const end = offset + (request.limit ?? 50);
			return Response.json({
				logs: entries.slice(offset, end),
				nextCursor: end < entries.length ? String(end) : null
			});
		}
		case '/api/logs/get':
			return Response.json({ log: logs.find(entry => entry.id === request.id) ?? null });
		case '/api/logs/analytics/summary':
			return Response.json(summary(request));
		case '/api/logs/tail':
			return new Response(
				filtered(request)
					.slice(0, 10)
					.reverse()
					.map(entry => `event: log\ndata: ${JSON.stringify({ entry, cursor: entry.id })}\n\n`)
					.join(''),
				{ headers: { 'Content-Type': 'text/event-stream' } }
			);
	}
}
