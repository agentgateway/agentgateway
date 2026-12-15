import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useMemo } from 'react';

import { analyticsSummary } from '@/api/logsApi';
import { logTimeRangeToApi } from '@/components/DateRangePicker';
import { Tooltip } from '@/components/Primitives';
import { selectedConfiguredModelName } from '@/modelResolution';
import { formatUsd } from '@/pages/analytics/formatUsd';

const originalModelKey = 'agw.ai.original_model';

export type Activity = {
	requestModels: Set<string>;
	hours: number[];
	requests: number;
	errors: number;
	durationMs: number;
	cost: number;
};

export function useModelActivity(models: { name: string }[]) {
	const { data } = useQuery({
		queryKey: ['modelActivity'],
		queryFn: () =>
			analyticsSummary({
				timeRange: logTimeRangeToApi({ mode: 'preset', preset: '24h' }),
				groupBy: [{ field: 'requestModel' }, { field: 'attributes', key: originalModelKey }],
				bucketSeconds: 3600
			}),
		enabled: models.length > 0,
		staleTime: 60_000,
		retry: false
	});

	return useMemo(() => {
		if (!data?.timeRange.from) return;
		const start = Date.parse(data.timeRange.from);
		const activity = new Map<string, Activity>();
		const resolved = new Map<string, string>();
		for (const bucket of data.buckets) {
			const upstream = bucket.group.requestModel;
			if (typeof upstream !== 'string') continue;
			// The Models table uses the caller's name, while Analytics filters on the rewritten name.
			const original = bucket.group[originalModelKey];
			const requested = typeof original === 'string' && original ? original : upstream;
			const name = resolved.get(requested) ?? selectedConfiguredModelName(requested, models);
			resolved.set(requested, name);
			if (!name) continue;
			const hour = Math.floor((Date.parse(bucket.start) - start) / 3600000);
			if (hour < 0 || hour >= 24) continue;
			let row = activity.get(name);
			if (!row) {
				row = {
					requestModels: new Set(),
					hours: Array(24).fill(0),
					requests: 0,
					errors: 0,
					durationMs: 0,
					cost: 0
				};
				activity.set(name, row);
			}
			row.requestModels.add(upstream);
			row.hours[hour] += bucket.requests;
			row.requests += bucket.requests;
			row.errors += bucket.errors;
			row.durationMs += bucket.durationMs;
			row.cost += bucket.cost ?? 0;
		}
		return activity;
	}, [data, models]);
}

const compact = new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 });

export function ModelActivity({ name, data }: { name: string; data?: Activity }) {
	if (!data?.requests) return <span className="muted-copy">No traffic</span>;
	const peak = Math.max(...data.hours);
	const points = data.hours.map((count, i) => `${i * 4},${23 - (count / peak) * 21}`).join(' ');
	const requests = data.requests.toLocaleString();
	return (
		<Tooltip
			content={
				<span className="model-activity-details">
					<span>Requests</span>
					<strong>{requests}</strong>
					<span>Error rate</span>
					<strong>{((100 * data.errors) / data.requests).toFixed(2)}%</strong>
					<span>Avg latency</span>
					<strong>{Math.round(data.durationMs / data.requests).toLocaleString()} ms</strong>
					<span>Cost</span>
					<strong>{formatUsd(data.cost)}</strong>
				</span>
			}
		>
			<Link
				className="model-activity"
				to="/llm/analytics"
				search={{ model: [...data.requestModels].join(','), metric: 'requests' }}
				aria-label={`View analytics for ${name}, ${requests} requests in the last 24 hours`}
			>
				<svg aria-hidden="true" width="94" height="25" viewBox="-1 0 94 25">
					<polygon points={`0,25 ${points} 92,25`} fill="currentColor" opacity=".1" />
					<polyline
						points={points}
						fill="none"
						stroke="currentColor"
						strokeWidth="1.6"
						strokeLinejoin="round"
						strokeLinecap="round"
					/>
				</svg>
				{compact.format(data.requests)}
			</Link>
		</Tooltip>
	);
}
