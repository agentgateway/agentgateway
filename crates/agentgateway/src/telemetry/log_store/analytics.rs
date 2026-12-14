use sqlx::{Database, QueryBuilder};

use super::{
	ANALYTICS_TOTALS_SELECT, AnalyticsDistributions, AnalyticsSummaryRequest, GroupBy, LogFilters,
	OUTPUT_TOKENS_PER_SECOND_BOUNDS, TTFT_BOUNDS_MS, TimeRange,
};

type PushFilters<DB> = fn(&mut QueryBuilder<DB>, Option<&TimeRange>, &LogFilters);

pub(super) fn summary_query<DB: Database>(
	request: &AnalyticsSummaryRequest,
	range: &TimeRange,
	bucket_seconds: i64,
	push_group_select: fn(&mut QueryBuilder<DB>, &[GroupBy]),
	push_filters: PushFilters<DB>,
) -> QueryBuilder<DB>
where
	i64: for<'q> sqlx::Encode<'q, DB> + sqlx::Type<DB>,
{
	let from = range.from.unwrap();
	let mut groups = "bucket_index".to_string();
	for idx in 0..request.group_by.len() {
		groups.push_str(&format!(", g{idx}"));
	}
	let mut qb = QueryBuilder::<DB>::new("WITH raw AS (SELECT * FROM request_logs WHERE 1=1");
	push_filters(&mut qb, Some(range), &request.filters);
	qb.push(") SELECT ");

	if DB::NAME == "PostgreSQL" {
		qb.push("CAST(FLOOR((EXTRACT(EPOCH FROM completed_at) - ")
			.push_bind(from.timestamp())
			.push(") / ")
			.push_bind(bucket_seconds)
			.push(") AS BIGINT) AS bucket_index");
	} else {
		qb.push("CAST((unixepoch(completed_at) - ")
			.push_bind(from.timestamp())
			.push(") / ")
			.push_bind(bucket_seconds)
			.push(" AS INTEGER) AS bucket_index");
	}
	if !request.group_by.is_empty() {
		qb.push(", ");
		push_group_select(&mut qb, &request.group_by);
	}
	qb.push(", ").push(ANALYTICS_TOTALS_SELECT);
	if request.include_distributions {
		for (prefix, value, bounds) in [
			("ttft", "time_to_first_token_ms", TTFT_BOUNDS_MS),
			(
				"rate",
				"1000.0 / NULLIF(time_per_output_token_ms, 0)",
				OUTPUT_TOKENS_PER_SECOND_BOUNDS,
			),
		] {
			for (i, lower) in bounds.iter().enumerate() {
				qb.push(format!(", COUNT(*) FILTER (WHERE {value} >= {lower}"));
				if let Some(upper) = bounds.get(i + 1) {
					qb.push(format!(" AND {value} < {upper}"));
				}
				qb.push(format!(") AS {prefix}_{lower}"));
			}
		}
	}
	qb.push(" FROM raw GROUP BY ").push(groups);

	qb.push(" ORDER BY bucket_index ASC");
	qb
}

impl AnalyticsDistributions {
	pub(super) fn from_counts(count: impl Fn(&str) -> sqlx::Result<i64>) -> sqlx::Result<Self> {
		let mut result = Self::default();
		for (prefix, bounds, bins) in [
			("ttft", TTFT_BOUNDS_MS, &mut result.ttft),
			(
				"rate",
				OUTPUT_TOKENS_PER_SECOND_BOUNDS,
				&mut result.output_tokens_per_second,
			),
		] {
			for bound in bounds {
				let n = count(&format!("{prefix}_{bound}"))?;
				if n > 0 {
					bins.insert(bound.to_string(), n);
				}
			}
		}
		Ok(result)
	}
}
