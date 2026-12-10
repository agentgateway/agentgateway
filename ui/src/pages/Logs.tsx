import { useNavigate } from '@tanstack/react-router';
import { Dropdown as AntDropdown, Button, Checkbox, Table, type TableColumnsType, Tag } from 'antd';
import DOMPurify from 'dompurify';
import {
	ArrowRight,
	Braces,
	ChevronDown,
	ChevronRight,
	Download,
	Ellipsis,
	List,
	MessageSquare,
	RefreshCw,
	Settings,
	Shield,
	ShieldBan,
	ShieldEllipsis,
	User,
	Wrench
} from 'lucide-react';
import { marked } from 'marked';
import {
	Fragment,
	type ReactNode,
	useCallback,
	useEffect,
	useLayoutEffect,
	useMemo,
	useRef,
	useState
} from 'react';

import { analyticsSummary, getLog, searchLogs, streamLogs } from '@/api/logsApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import {
	bucketCountForRange,
	bucketSecondsForRange,
	DateRangePicker,
	isPresetRange,
	type LogTimeRange,
	logTimeRangeLabel,
	logTimeRangeToApi,
	toDateTimeLocal
} from '@/components/DateRangePicker';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { MultiCheckboxDropdown } from '@/components/MultiCheckboxDropdown';
import {
	Drawer,
	EmptyState,
	FieldGroup,
	formatDate,
	formatNumber,
	formatRelativeTime,
	JsonBlock,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import {
	type AccessLogConfig,
	promptCompletionLoggingEnabled,
	providerDisplayName,
	setPromptCompletionLogging,
	setUiLogAttributeExpressions,
	uiLogAttributeExpressions
} from '@/config';
import { contentKeys } from '@/contentKeys';
import { queryParam, useStickyQueryParam } from '@/drawerRouteState';
import { useConfigResourcesByKind, useRawGatewayConfig, useUpdateConfig } from '@/hooks';
import { currentLanguage, tr, useAppLanguage } from '@/i18n';
import { llmModelOptions } from '@/llmModelOptions';
import {
	ANALYTICS_DIMENSIONS,
	AnalyticsBreakdownChart,
	type AnalyticsDimension,
	type AnalyticsMeasure,
	AnalyticsTimelineChart,
	analyticsBreakdownData,
	analyticsDimensionAllLabel,
	analyticsDimensionFilterLabel,
	analyticsDimensionLabel,
	analyticsDimensionLowerLabel,
	analyticsDimensionSearchLabel,
	analyticsFilterOptions,
	analyticsFilterOptionsFromResponse,
	analyticsFiltersKey,
	analyticsGroupBy,
	analyticsLogFilters,
	analyticsTimelineData,
	emptyAnalyticsFilterOptions,
	isAnalyticsDimension,
	mergeAnalyticsFilterOptions
} from '@/pages/analytics/AnalyticsCharts';
import type {
	AnalyticsGroup,
	AnalyticsTimeBucket,
	GatewayConfig,
	LogEntry,
	SearchLogsResponse,
	TimeRange
} from '@/types';

export function LogsPage() {
	const navigate = useNavigate({ from: '/llm/logs' });
	const modelQuery = useConfigResourcesByKind('llm.model');
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel');
	const providerQuery = useConfigResourcesByKind('llm.provider');
	const frontendPolicyQuery = useConfigResourcesByKind('frontend.policy');
	const configQueries = [modelQuery, virtualModelQuery, providerQuery, frontendPolicyQuery];
	const configDataLoading = configQueries.some(query => query.isLoading);

	const updateConfig = useUpdateConfig();
	const models = useMemo(
		() =>
			llmModelOptions({
				models: modelQuery.data?.resources.map(resource => resource.value),
				virtualModels: virtualModelQuery.data?.resources.map(resource => resource.value),
				providers: providerQuery.data?.resources.map(resource => resource.value)
			}),
		[modelQuery.data, virtualModelQuery.data, providerQuery.data]
	);
	const promptLoggingEnabled = promptCompletionLoggingEnabled(
		frontendPolicyQuery.data?.resources.find(resource => resource.id === 'accessLog')?.value as
			| AccessLogConfig
			| undefined
	);
	const [settings, setSettings] = useStickyQueryParam('settings');
	const rawConfig = useRawGatewayConfig({ enabled: settings === 'logs' });
	const configDataError =
		configQueries.find(query => query.error)?.error ?? rawConfig.error ?? null;
	const [linkedLogId, setLinkedLogId] = useState(() => queryParam('log'));
	const [logFilters, setLogFilters] = useState<Record<AnalyticsDimension, string[]>>(
		emptyAnalyticsFilterOptions
	);
	const [filterOptionMap, setFilterOptionMap] = useState<Record<AnalyticsDimension, string[]>>(
		emptyAnalyticsFilterOptions
	);
	const [status, setStatus] = useState('');
	const [stream, setStream] = useState(false);
	const [response, setResponse] = useState<SearchLogsResponse>({ logs: [] });
	const [expanded, setExpanded] = useState<LogEntry | null>(null);
	const [expandedId, setExpandedId] = useState<string | null>(null);
	const [expandedLoading, setExpandedLoading] = useState(false);
	const [loading, setLoading] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const abortRef = useRef<AbortController | null>(null);
	const loadSeqRef = useRef(0);
	const detailSeqRef = useRef(0);
	const detailLoadingTimerRef = useRef<number | null>(null);
	const filterOptionsSeqRef = useRef(0);
	const filters = useMemo(
		() => ({
			...analyticsLogFilters(logFilters),
			httpStatus: status ? [Number(status)] : []
		}),
		[logFilters, status]
	);
	const visibleLogs = useMemo(() => {
		if (!expanded || !expandedId || response.logs.some(entry => entry.id === expandedId))
			return response.logs;
		return [expanded, ...response.logs];
	}, [expanded, expandedId, response.logs]);

	const load = useCallback(async () => {
		const loadSeq = loadSeqRef.current + 1;
		loadSeqRef.current = loadSeq;
		setError(null);
		setLoading(true);
		try {
			const logs = await searchLogs({
				limit: 100,
				filters,
				includeAttributes: true
			});
			if (loadSeq !== loadSeqRef.current) return;
			setResponse(logs);
		} catch (err) {
			if (loadSeq !== loadSeqRef.current) return;
			setError(err instanceof Error ? err.message : tr('llmOps.logs.loadLogsFailedFallback'));
		} finally {
			if (loadSeq === loadSeqRef.current) setLoading(false);
		}
	}, [filters]);

	useEffect(() => {
		void load();
	}, [load]);

	useEffect(() => {
		const loadSeq = filterOptionsSeqRef.current + 1;
		filterOptionsSeqRef.current = loadSeq;
		void (async () => {
			try {
				const analytics = await analyticsSummary({
					filters: analyticsLogFilters(logFilters),
					groupBy: [],
					bucketCount: 1
				});
				if (loadSeq !== filterOptionsSeqRef.current) return;
				const discoveredOptions =
					analyticsFilterOptionsFromResponse(analytics.filterOptions) ??
					analyticsFilterOptions(analytics.groups);
				setFilterOptionMap(current =>
					mergeAnalyticsFilterOptions(current, discoveredOptions, logFilters)
				);
			} catch {
				if (loadSeq !== filterOptionsSeqRef.current) return;
				setFilterOptionMap(current =>
					mergeAnalyticsFilterOptions(
						current,
						{
							...emptyAnalyticsFilterOptions(),
							model: models.map(item => item.name)
						},
						logFilters
					)
				);
			}
		})();
	}, [logFilters, models]);

	useEffect(() => {
		abortRef.current?.abort();
		if (!stream) return;
		const controller = new AbortController();
		abortRef.current = controller;
		void (async () => {
			try {
				for await (const event of streamLogs({ limit: 100, filters }, controller.signal)) {
					setResponse(current => ({
						...current,
						logs: [event.entry, ...current.logs].slice(0, 200)
					}));
				}
			} catch (err) {
				if (!controller.signal.aborted)
					setError(err instanceof Error ? err.message : tr('llmOps.logs.streamFailedFallback'));
			}
		})();
		return () => controller.abort();
	}, [stream, filters]);

	useEffect(() => {
		function syncLinkedLogId() {
			setLinkedLogId(queryParam('log'));
		}
		window.addEventListener('popstate', syncLinkedLogId);
		return () => window.removeEventListener('popstate', syncLinkedLogId);
	}, []);

	function setLinkedLogQuery(next: string | null) {
		setLinkedLogId(next);
		void navigate({
			to: '/llm/logs',
			replace: true,
			resetScroll: false,
			search: previous => {
				const search = { ...(previous as Record<string, unknown>) };
				if (next) search.log = next;
				else delete search.log;
				return search;
			}
		});
	}

	const stopDeferredExpandedLoading = useCallback(() => {
		if (detailLoadingTimerRef.current != null) {
			window.clearTimeout(detailLoadingTimerRef.current);
			detailLoadingTimerRef.current = null;
		}
		setExpandedLoading(false);
	}, []);

	const startDeferredExpandedLoading = useCallback(() => {
		stopDeferredExpandedLoading();
		detailLoadingTimerRef.current = window.setTimeout(() => {
			detailLoadingTimerRef.current = null;
			setExpandedLoading(true);
		}, 180);
	}, [stopDeferredExpandedLoading]);

	const loadExpandedLog = useCallback(
		async (logId: string, fallback?: LogEntry) => {
			const detailSeq = detailSeqRef.current + 1;
			detailSeqRef.current = detailSeq;
			setExpandedId(logId);
			setExpanded(fallback ?? null);
			startDeferredExpandedLoading();
			try {
				const detail = await getLog(logId);
				if (detailSeq !== detailSeqRef.current) return;
				const nextLog = detail.log ?? fallback ?? null;
				setExpanded(nextLog);
			} catch (err) {
				if (detailSeq !== detailSeqRef.current) return;
				setError(err instanceof Error ? err.message : tr('llmOps.logs.loadDetailFailedFallback'));
			} finally {
				if (detailSeq === detailSeqRef.current) stopDeferredExpandedLoading();
			}
		},
		[startDeferredExpandedLoading, stopDeferredExpandedLoading]
	);

	useEffect(() => {
		if (!linkedLogId) {
			setExpandedId(null);
			setExpanded(null);
			stopDeferredExpandedLoading();
			return;
		}
		if (linkedLogId === expandedId) return;
		const fallback = response.logs.find(entry => entry.id === linkedLogId);
		void loadExpandedLog(linkedLogId, fallback);
	}, [linkedLogId, expandedId, response.logs, loadExpandedLog, stopDeferredExpandedLoading]);

	async function expand(entry: LogEntry) {
		if (expandedId === entry.id) {
			setLinkedLogQuery(null);
			setExpandedId(null);
			setExpanded(null);
			stopDeferredExpandedLoading();
			return;
		}
		setLinkedLogQuery(entry.id);
		await loadExpandedLog(entry.id, entry);
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('nav.logs')}
				description={tr('llmOps.logs.pageDescription')}
				actions={
					<div className="button-row">
						<Button icon={<Settings size={16} />} onClick={() => setSettings('logs')}>
							{tr('nav.settings')}
						</Button>
						<Button
							icon={<RefreshCw size={16} className={loading ? 'spin' : undefined} />}
							disabled={loading}
							onClick={load}
						>
							{tr('common.refresh')}
						</Button>
					</div>
				}
			/>
			{configDataLoading ? (
				<StatusBanner state="loading" title={tr('llmOps.shared.loadingLlmConfig')} />
			) : configDataError ? (
				<StatusBanner state="bad" title={tr('llmOps.shared.configApiUnavailable')}>
					{configDataError.message}
				</StatusBanner>
			) : null}
			{error ? (
				<StatusBanner state="bad" title={tr('llmOps.logs.apiErrorTitle')}>
					{error}
				</StatusBanner>
			) : null}
			{updateConfig.isError ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{updateConfig.error.message}
				</StatusBanner>
			) : null}
			<Panel>
				<div className="logs-filter-bar">
					{ANALYTICS_DIMENSIONS.map(meta => {
						const dimension = meta.value;
						const allLabel = analyticsDimensionAllLabel(dimension);
						return (
							<MultiCheckboxDropdown
								kind="filter"
								key={dimension}
								label={analyticsDimensionFilterLabel(dimension)}
								options={filterOptionMap[dimension].map(value => ({
									value,
									label: value
								}))}
								values={logFilters[dimension]}
								placeholder={allLabel}
								allLabel={allLabel}
								searchLabel={analyticsDimensionSearchLabel(dimension)}
								onChange={values =>
									setLogFilters(current => withAnalyticsFilter(current, dimension, values))
								}
							/>
						);
					})}
					<MultiCheckboxDropdown
						kind="filter"
						label={tr('llmOps.logs.httpStatus')}
						options={[
							{ value: '200', label: tr('llmOps.logs.httpStatus200') },
							{ value: '400', label: tr('llmOps.logs.httpStatus400') },
							{ value: '401', label: tr('llmOps.logs.httpStatus401') },
							{ value: '403', label: tr('llmOps.logs.httpStatus403') },
							{ value: '404', label: tr('llmOps.logs.httpStatus404') },
							{ value: '429', label: tr('llmOps.logs.httpStatus429') },
							{ value: '500', label: tr('llmOps.logs.httpStatus500') }
						]}
						values={status ? [status] : []}
						placeholder={tr('llmOps.logs.anyStatus')}
						allLabel={tr('llmOps.logs.anyStatus')}
						onChange={values => setStatus(values.at(-1) ?? '')}
					/>
					<Checkbox
						className="logs-stream-toggle"
						checked={stream}
						onChange={event => setStream(event.target.checked)}
					>
						{tr('llmOps.logs.stream')}
					</Checkbox>
					{hasAnalyticsFilters(logFilters) || status ? (
						<Button
							onClick={() => {
								setLogFilters(current =>
									hasAnalyticsFilters(current) ? emptyAnalyticsFilterOptions() : current
								);
								setStatus('');
							}}
						>
							{tr('llmOps.logs.clearFilters')}
						</Button>
					) : null}
				</div>
			</Panel>

			<Panel className="logs-results-panel">
				{visibleLogs.length === 0 ? (
					<EmptyState
						title={loading ? tr('llmOps.logs.loadingTitle') : tr('llmOps.logs.emptyTitle')}
						description={
							loading ? tr('llmOps.logs.loadingDescription') : tr('llmOps.logs.emptyDescription')
						}
					/>
				) : (
					<Table<LogEntry>
						className="log-table"
						rowKey="id"
						size="small"
						tableLayout="fixed"
						pagination={false}
						scroll={{ x: 860 }}
						dataSource={visibleLogs}
						columns={[...getLogColumns(), Table.EXPAND_COLUMN]}
						rowClassName={entry =>
							`log-row${expandedId === entry.id ? ' expanded' : ''}${logStatusBad(entry) ? ' bad' : ''}`
						}
						onRow={entry => ({ onClick: () => void expand(entry) })}
						expandable={{
							expandedRowKeys: expandedId ? [expandedId] : [],
							columnWidth: 34,
							expandIcon: ({ expanded: open, record }) => (
								<Button
									type="text"
									size="small"
									aria-expanded={open}
									aria-label={
										open
											? tr('llmOps.logs.collapseLogAriaLabel')
											: tr('llmOps.logs.expandLogAriaLabel')
									}
									icon={<ChevronDown className="log-call-chevron" size={16} />}
									onClick={event => {
										event.stopPropagation();
										void expand(record);
									}}
								/>
							),
							// rc-table keeps collapsed rows' content mounted, so render only the open one.
							expandedRowRender: entry =>
								entry.id !== expandedId ? null : (
									<div className="expanded-log">
										{expandedLoading ? (
											<StatusBanner state="loading" title={tr('llmOps.logs.loadingPayloadTitle')} />
										) : null}
										<LogDetailView
											entry={expanded ?? entry}
											promptLoggingEnabled={promptLoggingEnabled}
											onOpenSettings={() => setSettings('logs')}
										/>
									</div>
								)
						}}
						footer={() =>
							loading
								? tr('llmOps.logs.refreshing')
								: tr('llmOps.logs.showingRecentCalls', {
										count: formatNumber(visibleLogs.length)
									})
						}
					/>
				)}
			</Panel>

			{settings === 'logs' && rawConfig.data ? (
				<LogsSettingsDrawer
					config={rawConfig.data}
					enabled={promptLoggingEnabled}
					attributes={uiLogAttributeExpressions(rawConfig.data)}
					saving={updateConfig.isPending}
					saveError={updateConfig.isError ? updateConfig.error.message : null}
					onClose={() => setSettings(null, 'replace')}
					onSave={values =>
						updateConfig.mutate(
							next => {
								setPromptCompletionLogging(next, values.enabled);
								setUiLogAttributeExpressions(next, values.attributes);
							},
							{
								onSuccess: () => setSettings(null, 'replace')
							}
						)
					}
				/>
			) : null}
		</div>
	);
}

function LogsSettingsDrawer(props: {
	config?: GatewayConfig | null;
	enabled: boolean;
	attributes: { user: string; group: string };
	saving: boolean;
	saveError?: string | null;
	onClose: () => void;
	onSave: (values: { enabled: boolean; attributes: { user: string; group: string } }) => void;
}) {
	const [enabled, setEnabled] = useState(props.enabled);
	const [userExpression, setUserExpression] = useState(props.attributes.user);
	const [groupExpression, setGroupExpression] = useState(props.attributes.group);
	const dirty =
		enabled !== props.enabled ||
		userExpression !== props.attributes.user ||
		groupExpression !== props.attributes.group;
	useEffect(() => setEnabled(props.enabled), [props.enabled]);
	useEffect(() => {
		setUserExpression(props.attributes.user);
		setGroupExpression(props.attributes.group);
	}, [props.attributes.group, props.attributes.user]);
	const values = {
		enabled,
		attributes: { user: userExpression, group: groupExpression }
	};
	return (
		<Drawer
			title={tr('llmOps.logs.settingsTitle')}
			onClose={props.onClose}
			dirty={dirty}
			saving={props.saving}
			footer={requestClose => (
				<ConfigDiffSaveActions
					config={props.config}
					diffTitle={tr('llmOps.logs.settingsDiffTitle')}
					saveLabel={tr('llmOps.logs.saveSettings')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={() => props.onSave(values)}
					applyDiff={next => {
						setPromptCompletionLogging(next, values.enabled);
						setUiLogAttributeExpressions(next, values.attributes);
					}}
				/>
			)}
		>
			<Checkbox
				className="log-prompt-option"
				checked={enabled}
				onChange={event => setEnabled(event.target.checked)}
			>
				<span className="log-prompt-option-text">
					<strong>{tr('llmOps.logs.includePromptsLabel')}</strong>
					<small>{tr('llmOps.logs.includePromptsDescription')}</small>
				</span>
			</Checkbox>
			<section className="policy-form-section log-attribute-settings">
				<div className="policy-form-section-header">
					<span className="policy-form-section-icon compact">
						<User size={16} />
					</span>
					<div>
						<h4>{tr('llmOps.logs.requestIdentityTitle')}</h4>
						<p>{tr('llmOps.logs.requestIdentityDescription')}</p>
					</div>
				</div>
				<div className="policy-form-section-body">
					<FieldGroup
						label={tr('llmOps.logs.userAttribute')}
						tooltip={tr('llmOps.logs.userAttributeTooltip')}
					>
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={userExpression}
							onChange={setUserExpression}
							placeholder="apiKey.user"
						/>
					</FieldGroup>
					<FieldGroup
						label={tr('llmOps.logs.groupAttribute')}
						tooltip={tr('llmOps.logs.groupAttributeTooltip')}
					>
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={groupExpression}
							onChange={setGroupExpression}
							placeholder="apiKey.group"
						/>
					</FieldGroup>
				</div>
			</section>
			{props.saveError ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{props.saveError}
				</StatusBanner>
			) : null}
		</Drawer>
	);
}

function withAnalyticsFilter(
	filters: Record<AnalyticsDimension, string[]>,
	dimension: AnalyticsDimension,
	values: string[]
) {
	const next = { ...filters, [dimension]: values };
	return analyticsFiltersKey(next) === analyticsFiltersKey(filters) ? filters : next;
}

function hasAnalyticsFilters(filters: Record<AnalyticsDimension, string[]>) {
	return ANALYTICS_DIMENSIONS.some(item => filters[item.value].length > 0);
}

type AnalyticsUrlState = {
	timeRange: LogTimeRange;
	groupBy: AnalyticsDimension[];
	filters: Record<AnalyticsDimension, string[]>;
	metric: AnalyticsMetric;
};

type AnalyticsMetric = AnalyticsMeasure;

function readAnalyticsUrlState(): AnalyticsUrlState {
	const params = new URLSearchParams(window.location.search);
	const groupBy = uniqueAnalyticsDimensions(
		(params.get('groupBy') ?? '')
			.split(',')
			.filter((value): value is AnalyticsDimension => isAnalyticsDimension(value))
	);
	return {
		timeRange: readAnalyticsTimeRange(params),
		groupBy,
		filters: {
			model: readRepeatedParam(params, 'model'),
			user: readRepeatedParam(params, 'user'),
			group: readRepeatedParam(params, 'group'),
			provider: readRepeatedParam(params, 'provider'),
			userAgent: readRepeatedParam(params, 'userAgent')
		},
		metric: readAnalyticsMetric(params)
	};
}

function writeAnalyticsUrlState(state: AnalyticsUrlState) {
	const params = new URLSearchParams();
	if (state.timeRange.mode === 'preset') {
		if (state.timeRange.preset !== '24h') params.set('range', state.timeRange.preset);
	} else {
		const from = new Date(state.timeRange.fromLocal);
		const to = new Date(state.timeRange.toLocal);
		if (Number.isFinite(from.getTime()) && Number.isFinite(to.getTime())) {
			params.set('from', from.toISOString());
			params.set('to', to.toISOString());
		}
	}
	if (state.groupBy.length > 0) params.set('groupBy', state.groupBy.join(','));
	if (state.metric !== 'tokens') params.set('metric', state.metric);
	for (const dimension of ANALYTICS_DIMENSIONS.map(item => item.value)) {
		for (const value of state.filters[dimension]) {
			params.append(dimension, value);
		}
	}
	const nextSearch = params.toString();
	const nextUrl = `${window.location.pathname}${nextSearch ? `?${nextSearch}` : ''}${window.location.hash}`;
	if (nextUrl !== `${window.location.pathname}${window.location.search}${window.location.hash}`) {
		window.history.replaceState(null, '', nextUrl);
	}
}

function readAnalyticsMetric(params: URLSearchParams): AnalyticsMetric {
	const value = params.get('metric');
	return value === 'cost' || value === 'requests' || value === 'tokens' ? value : 'tokens';
}

function readAnalyticsTimeRange(params: URLSearchParams): LogTimeRange {
	const range = params.get('range');
	if (range && isPresetRange(range)) return { mode: 'preset', preset: range };
	const from = params.get('from');
	const to = params.get('to');
	if (from && to) {
		const fromDate = new Date(from);
		const toDate = new Date(to);
		if (
			Number.isFinite(fromDate.getTime()) &&
			Number.isFinite(toDate.getTime()) &&
			fromDate < toDate
		) {
			return {
				mode: 'absolute',
				fromLocal: toDateTimeLocal(fromDate),
				toLocal: toDateTimeLocal(toDate)
			};
		}
	}
	return { mode: 'preset', preset: '24h' };
}

function readRepeatedParam(params: URLSearchParams, key: AnalyticsDimension) {
	return sortedUnique(
		params
			.getAll(key)
			.flatMap(value => value.split(','))
			.filter(Boolean)
	);
}

function uniqueAnalyticsDimensions(values: AnalyticsDimension[]) {
	return ANALYTICS_DIMENSIONS.map(item => item.value).filter(dimension =>
		values.includes(dimension)
	);
}

export function AnalyticsPage() {
	const language = useAppLanguage();
	const initialUrlState = useMemo(readAnalyticsUrlState, []);
	const [timeRange, setTimeRange] = useState<LogTimeRange>(initialUrlState.timeRange);
	const [groupBy, setGroupBy] = useState<AnalyticsDimension[]>(initialUrlState.groupBy);
	const [filters, setFilters] = useState<Record<AnalyticsDimension, string[]>>(
		initialUrlState.filters
	);
	const [metric, setMetric] = useState<AnalyticsMetric>(initialUrlState.metric);
	const [buckets, setBuckets] = useState<AnalyticsTimeBucket[]>([]);
	const [summaryRange, setSummaryRange] = useState<TimeRange | null>(null);
	const [bucketSeconds, setBucketSeconds] = useState<number | null>(null);
	const [usage, setUsage] = useState<AnalyticsGroup[]>([]);
	const [filterOptionMap, setFilterOptionMap] = useState<Record<AnalyticsDimension, string[]>>(
		emptyAnalyticsFilterOptions
	);
	const [loading, setLoading] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const loadSeqRef = useRef(0);
	const selectedGroupBy: AnalyticsDimension[] = groupBy;
	const groupByKey = selectedGroupBy.join(',');
	const [optionScope, setOptionScope] = useState({ timeRange, groupByKey });
	if (optionScope.timeRange !== timeRange || optionScope.groupByKey !== groupByKey) {
		setOptionScope({ timeRange, groupByKey });
		setFilterOptionMap(emptyAnalyticsFilterOptions());
	}
	const analyticsState = useMemo(
		() => ({
			timeRange,
			groupBy: selectedGroupBy,
			filters,
			metric
		}),
		[timeRange, selectedGroupBy, filters, metric]
	);

	useEffect(() => {
		writeAnalyticsUrlState(analyticsState);
	}, [analyticsState]);

	useEffect(() => {
		function onPopState() {
			const next = readAnalyticsUrlState();
			setTimeRange(next.timeRange);
			setGroupBy(next.groupBy);
			setFilters(next.filters);
			setMetric(next.metric);
		}
		window.addEventListener('popstate', onPopState);
		return () => window.removeEventListener('popstate', onPopState);
	}, []);

	const load = useCallback(async () => {
		const loadSeq = loadSeqRef.current + 1;
		loadSeqRef.current = loadSeq;
		setError(null);
		setLoading(true);
		try {
			const apiTimeRange = logTimeRangeToApi(timeRange);
			const logFilters = analyticsLogFilters(filters);
			const analytics = await analyticsSummary({
				timeRange: apiTimeRange,
				filters: logFilters,
				groupBy: selectedGroupBy.map(analyticsGroupBy),
				bucketCount: bucketCountForRange(timeRange),
				bucketSeconds: bucketSecondsForRange(timeRange)
			});
			if (loadSeq !== loadSeqRef.current) return;
			setBuckets(analytics.buckets);
			setSummaryRange(analytics.timeRange);
			setBucketSeconds(analytics.bucketSeconds);
			setUsage(analytics.groups);
			const discoveredOptions =
				analyticsFilterOptionsFromResponse(analytics.filterOptions) ??
				analyticsFilterOptions(analytics.groups, selectedGroupBy);
			setFilterOptionMap(current =>
				mergeAnalyticsFilterOptions(current, discoveredOptions, filters)
			);
		} catch (err) {
			if (loadSeq !== loadSeqRef.current) return;
			setError(err instanceof Error ? err.message : tr('llmOps.analytics.loadFailedFallback'));
		} finally {
			if (loadSeq === loadSeqRef.current) setLoading(false);
		}
	}, [timeRange, selectedGroupBy, filters]);

	useEffect(() => {
		void load();
	}, [load]);

	function updateGroupBy(next: string[]) {
		const normalized = next.filter((value): value is AnalyticsDimension =>
			isAnalyticsDimension(value)
		);
		setGroupBy(current => (current.join(',') === normalized.join(',') ? current : normalized));
	}

	function updateFilter(dimension: AnalyticsDimension, values: string[]) {
		setFilters(current => withAnalyticsFilter(current, dimension, values));
	}

	const requestedRange = useMemo(() => logTimeRangeToApi(timeRange), [timeRange]);
	const effectiveBucketSeconds = bucketSeconds ?? bucketSecondsForRange(timeRange);
	const timeline = useMemo(
		() =>
			analyticsTimelineData(
				buckets,
				summaryRange ?? requestedRange,
				effectiveBucketSeconds,
				selectedGroupBy,
				metric,
				language
			),
		[
			buckets,
			summaryRange,
			requestedRange,
			effectiveBucketSeconds,
			selectedGroupBy,
			metric,
			language
		]
	);
	const chartData = useMemo(
		() => analyticsBreakdownData(usage, selectedGroupBy, metric, language),
		[usage, selectedGroupBy, metric, language]
	);
	const totalTokens = usage.reduce((sum, item) => sum + item.totalTokens, 0);
	const totalRequests = usage.reduce((sum, item) => sum + item.requests, 0);
	const totalCost = usage.reduce((sum, item) => sum + analyticsRecordCost(item), 0);

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('nav.analytics')}
				description={tr('llmOps.analytics.pageDescription')}
				actions={
					<div className="button-row">
						<AnalyticsExportDropdown
							buckets={buckets}
							groupBy={selectedGroupBy}
							disabled={loading || !buckets.length}
						/>
						<DateRangePicker value={timeRange} onChange={setTimeRange} />
					</div>
				}
			/>
			{error ? (
				<StatusBanner state="bad" title={tr('llmOps.analytics.apiErrorTitle')}>
					{error}
				</StatusBanner>
			) : null}
			<Panel>
				<div className="analytics-controls">
					<div className="analytics-controls-left">
						<MultiCheckboxDropdown
							kind="group"
							label={tr('llmOps.analytics.groupBy')}
							options={ANALYTICS_DIMENSIONS.map(dimension => ({
								value: dimension.value,
								label: analyticsDimensionLabel(dimension.value)
							}))}
							values={selectedGroupBy}
							placeholder={tr('llmOps.analytics.total')}
							allLabel={tr('llmOps.analytics.total')}
							onChange={updateGroupBy}
						/>
						{ANALYTICS_DIMENSIONS.map(meta => {
							const dimension = meta.value;
							const allLabel = analyticsDimensionAllLabel(dimension);
							return (
								<MultiCheckboxDropdown
									kind="filter"
									key={dimension}
									label={analyticsDimensionFilterLabel(dimension)}
									options={filterOptionMap[dimension].map(value => ({
										value,
										label: value
									}))}
									values={filters[dimension]}
									placeholder={allLabel}
									allLabel={allLabel}
									searchLabel={analyticsDimensionSearchLabel(dimension)}
									onChange={values => updateFilter(dimension, values)}
								/>
							);
						})}
					</div>
					<div className="analytics-controls-right">
						<FieldGroup label={tr('llmOps.analytics.measure')}>
							<EnumSelector
								ariaLabel={tr('llmOps.analytics.measure')}
								value={metric}
								options={[
									{ value: 'tokens', label: tr('llmOps.shared.tokens') },
									{ value: 'cost', label: tr('llmOps.shared.cost') },
									{ value: 'requests', label: tr('llmOps.shared.requests') }
								]}
								onChange={setMetric}
							/>
						</FieldGroup>
					</div>
				</div>
			</Panel>
			<Panel className="monitoring-activity-card">
				<div className="monitoring-card-header">
					<div>
						<h3>{tr('llmOps.analytics.trafficOverTime')}</h3>
						<p>
							{loading
								? tr('llmOps.analytics.loadingAnalytics')
								: tr('llmOps.analytics.trafficSummary', {
										cost: formatCost(totalCost),
										tokens: formatNumber(totalTokens),
										calls: formatNumber(totalRequests)
									})}
						</p>
					</div>
					<span className="muted-copy">{logTimeRangeLabel(timeRange)}</span>
				</div>
				<AnalyticsTimelineChart data={timeline.data} measure={metric} series={timeline.series} />
			</Panel>
			<Panel className="monitoring-activity-card">
				<div className="monitoring-card-header">
					<div>
						<h3>{tr('llmOps.analytics.breakdownTitle')}</h3>
						<p>
							{selectedGroupBy.length
								? tr('llmOps.analytics.breakdownBy', {
										metric: analyticsMetricLabel(metric),
										dimension: selectedGroupBy
											.map(dimension => analyticsDimensionLowerLabel(dimension))
											.join(tr('llmOps.analytics.dimensionSeparator'))
									})
								: tr('llmOps.analytics.breakdownTotal', {
										metric: analyticsMetricLabel(metric)
									})}
						</p>
					</div>
				</div>
				<AnalyticsBreakdownChart data={chartData} measure={metric} />
			</Panel>
		</div>
	);
}

function sortedUnique(values: string[]) {
	return [...new Set(values.map(value => value.trim()).filter(Boolean))].sort((a, b) =>
		a.localeCompare(b)
	);
}

function AnalyticsExportDropdown(props: {
	buckets: AnalyticsTimeBucket[];
	groupBy: AnalyticsDimension[];
	disabled?: boolean;
}) {
	return (
		<AntDropdown
			transitionName=""
			disabled={props.disabled}
			trigger={['click']}
			placement="bottomRight"
			rootClassName="export-dropdown-menu"
			menu={{
				items: [{ key: 'csv', label: 'CSV' }],
				onClick: () => downloadAnalyticsCsv(props.buckets, props.groupBy)
			}}
		>
			<Button disabled={props.disabled} icon={<Download size={16} />}>
				{tr('llmOps.analytics.export')}
				<ChevronDown size={15} />
			</Button>
		</AntDropdown>
	);
}

function downloadAnalyticsCsv(buckets: AnalyticsTimeBucket[], groupBy: AnalyticsDimension[]) {
	const headers = [
		'start',
		...groupBy.map(dimension => dimension),
		'requests',
		'total_tokens',
		'cost'
	];
	const rows = buckets.map(bucket => [
		bucket.start,
		...groupBy.map(dimension => analyticsCsvGroupValue(bucket.group, dimension)),
		bucket.requests,
		bucket.totalTokens,
		bucket.cost ?? ''
	]);
	const csv = [headers, ...rows].map(row => row.map(csvCell).join(',')).join('\n');
	const blob = new Blob([`${csv}\n`], { type: 'text/csv;charset=utf-8' });
	const url = URL.createObjectURL(blob);
	const anchor = document.createElement('a');
	anchor.href = url;
	anchor.download = `agentgateway-analytics-${new Date().toISOString().slice(0, 10)}.csv`;
	anchor.click();
	URL.revokeObjectURL(url);
}

function analyticsCsvGroupValue(group: Record<string, unknown>, dimension: AnalyticsDimension) {
	if (dimension === 'model') return group.requestModel ?? group.model ?? '';
	if (dimension === 'provider') return group.provider ?? group.providerName ?? '';
	if (dimension === 'group') return group['agentgateway.group'] ?? group.group ?? '';
	if (dimension === 'userAgent') return group['user_agent.name'] ?? group.userAgent ?? '';
	return group['agentgateway.user'] ?? group.user ?? '';
}

function csvCell(value: unknown) {
	const text = value == null ? '' : String(value);
	return /[",\n\r]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

function analyticsMetricLabel(metric: AnalyticsMetric) {
	if (metric === 'requests') return tr('llmOps.shared.requests');
	if (metric === 'cost') return tr('llmOps.shared.cost');
	return tr('llmOps.shared.tokens');
}

function formatCost(value: number, minimumFractionDigits = 0) {
	let formatted: string;
	if (value === 0) formatted = '$0.00';
	else if (value >= 10) formatted = `$${value.toFixed(2)}`;
	else if (value >= 0.01) formatted = `$${value.toFixed(4)}`;
	else {
		// Sub-cent: show 2 significant figures in fixed decimal notation. Converting
		// through a number would turn sufficiently small values back into `6e-7`.
		const exponent = Math.floor(Math.log10(Math.abs(value)));
		const fractionDigits = Math.min(100, Math.max(2, 1 - exponent));
		const fixed = value.toFixed(fractionDigits).replace(/0+$/, '').replace(/\.$/, '');
		formatted = `$${fixed}`;
	}

	const decimal = formatted.indexOf('.');
	const fractionDigits = decimal < 0 ? 0 : formatted.length - decimal - 1;
	if (fractionDigits >= minimumFractionDigits) return formatted;
	return `${formatted}${decimal < 0 ? '.' : ''}${'0'.repeat(
		minimumFractionDigits - fractionDigits
	)}`;
}

function costFractionDigits(value: number) {
	const formatted = formatCost(value);
	const decimal = formatted.indexOf('.');
	return decimal < 0 ? 0 : formatted.length - decimal - 1;
}

function analyticsRecordCost(value: unknown) {
	if (!value || typeof value !== 'object') return 0;
	const record = value as Record<string, unknown>;
	for (const key of ['cost', 'totalCost', 'estimatedCost', 'usdCost']) {
		const number = Number(record[key]);
		if (Number.isFinite(number)) return number;
	}
	return 0;
}

type RenderedLogMessagePart =
	| { type: 'text'; text: string }
	| { type: 'toolCall'; id?: string; name: string; arguments?: unknown }
	| { type: 'toolResult'; id?: string; name?: string; content?: unknown; isError?: boolean }
	| { type: 'reasoning'; content?: unknown };

type RenderedLogMessage = {
	role: 'system' | 'user' | 'assistant' | 'tool';
	content: string;
	name?: string;
	parts?: RenderedLogMessagePart[];
	toolCalls?: Array<{ id?: string; name: string; arguments?: unknown }>;
	toolResults?: Array<{
		id?: string;
		name?: string;
		content?: unknown;
		isError?: boolean;
	}>;
	reasoning?: unknown[];
};

function originalModelForLog(entry: LogEntry) {
	const attributes =
		entry.attributes && typeof entry.attributes === 'object'
			? (entry.attributes as Record<string, unknown>)
			: {};
	const value = attributes['agw.ai.original_model'] ?? attributes.originalModel;
	return typeof value === 'string' && value.trim() ? value : null;
}

function logIdentity(entry: LogEntry) {
	const attributes =
		entry.attributes && typeof entry.attributes === 'object'
			? (entry.attributes as Record<string, unknown>)
			: {};
	const record = entry as unknown as Record<string, unknown>;
	return {
		user: stringValue(record.user ?? attributes['agentgateway.user'] ?? attributes.user),
		group: stringValue(record.group ?? attributes['agentgateway.group'] ?? attributes.group)
	};
}

function stringValue(value: unknown) {
	return typeof value === 'string' && value.trim() ? value.trim() : null;
}

function logMessagePreview(entry: LogEntry) {
	const prompt = payloadValue(entry, 'gen_ai.prompt', 'requestPrompt');
	const messages = messagesFromPrompt(prompt);
	const message =
		findLastMessage(messages, item => item.role === 'user' && Boolean(item.content.trim())) ??
		findLastMessage(messages, item => Boolean(item.content.trim()));
	const text = message?.content.trim() || entry.promptPreview?.trim() || entry.error || '';
	return text.length > 180 ? `${text.slice(0, 177)}...` : text;
}

function logTurn(entry: LogEntry) {
	const labels = {
		user: tr('llmOps.logs.roleUser'),
		assistant: tr('llmOps.logs.roleAssistant'),
		toolCall: tr('llmOps.shared.toolCall'),
		toolResult: tr('llmOps.shared.toolResult')
	};
	const input = entry.turn?.input ? labels[entry.turn.input] : null;
	const output = entry.turn?.output ? labels[entry.turn.output] : null;
	return [input, output].filter(Boolean).join(' → ');
}

function LogTurnBadge(props: { entry: LogEntry }) {
	const input = props.entry.turn?.input;
	const output = props.entry.turn?.output;
	const label = logTurn(props.entry) || tr('llmOps.logs.unknownTurn');
	const variant = `${input ?? 'unknown'}-${output ?? 'unknown'}`;
	const common =
		(input === 'user' || input === 'toolResult') &&
		(output === 'assistant' || output === 'toolCall');
	return (
		<Tooltip content={label}>
			<Button
				size="small"
				className={`log-turn-badge ${common ? variant : 'other'}`}
				aria-label={label}
			>
				{common ? (
					<>
						{input === 'user' ? <User size={13} /> : <Braces size={13} />}
						<ArrowRight size={10} />
						{output === 'assistant' ? <MessageSquare size={13} /> : <Wrench size={13} />}
					</>
				) : (
					<Ellipsis size={15} />
				)}
			</Button>
		</Tooltip>
	);
}

function findLastMessage(
	messages: RenderedLogMessage[],
	predicate: (message: RenderedLogMessage) => boolean
) {
	for (let index = messages.length - 1; index >= 0; index -= 1) {
		if (predicate(messages[index])) return messages[index];
	}
	return null;
}

function formatDuration(ms: number | null | undefined) {
	if (ms == null || !Number.isFinite(ms)) return tr('common.notAvailable');
	if (ms < 1000) return `${formatNumber(Math.round(ms))} ms`;
	if (ms < 10_000) return `${(ms / 1000).toFixed(2)} s`;
	if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
	return `${(ms / 60_000).toFixed(1)} min`;
}

function formatCompactNumber(value: number | null | undefined) {
	if (typeof value !== 'number') return '—';
	const language = currentLanguage();
	return new Intl.NumberFormat(language === 'en' ? undefined : language, {
		notation: 'compact',
		maximumFractionDigits: 1
	}).format(value);
}

// Telemetry reports some providers by their qualified gen_ai.provider.name.
const PROVIDER_ICON_ALIASES: Record<string, string> = {
	'gcp.gemini': 'gemini',
	'gcp.vertex_ai': 'vertex',
	'aws.bedrock': 'bedrock'
};

function providerIconName(name: string | null | undefined) {
	if (!name) return 'custom';
	const normalized = name.trim().toLowerCase();
	return PROVIDER_ICON_ALIASES[normalized] ?? normalized;
}

function logGuardrails(entry: LogEntry): Record<string, unknown>[] {
	const value = parseMaybeJson(attributeValue(entry.attributes, 'agw.ai.guardrails'));
	if (!Array.isArray(value)) return [];
	return value.filter(
		(item): item is Record<string, unknown> =>
			item != null && typeof item === 'object' && !Array.isArray(item)
	);
}

// Keyed by the fields each row shows instead of serializing the whole evaluation.
function guardrailKeys(guards: Record<string, unknown>[]) {
	return contentKeys(
		guards.map(guard => `${String(guard.phase)}:${String(guard.guard)}:${String(guard.action)}`)
	);
}

function LogGuardrailBadge(props: { entry: LogEntry }) {
	const guards = logGuardrails(props.entry);
	if (!guards.length) return null;
	const keys = guardrailKeys(guards);
	const rejected = guards.some(guard => guard.action === 'reject');
	const masked = guards.some(guard => guard.action === 'mask');
	const failedOpen = guards.some(guard => guard.action === 'failOpen');
	const state = rejected ? 'rejected' : failedOpen ? 'failed-open' : masked ? 'masked' : 'inactive';
	const label = rejected
		? tr('llmOps.logs.guardrailBadgeRejected')
		: failedOpen
			? tr('llmOps.logs.guardrailBadgeFailedOpen')
			: masked
				? tr('llmOps.logs.guardrailBadgeMasked')
				: tr('llmOps.logs.guardrailBadgeInactive');
	const Icon = rejected ? ShieldBan : masked ? ShieldEllipsis : Shield;
	return (
		<Tooltip
			content={
				<>
					<strong>{label}</strong>
					{guards.map((guard, index) => (
						<div key={keys[index]}>
							{String(guard.phase ?? '')}:{' '}
							{String(guard.guard ?? tr('llmOps.logs.guardrailDefaultNameLower'))} (
							{String(guard.action ?? tr('llmOps.shared.unknown'))})
						</div>
					))}
				</>
			}
		>
			<span className={`log-guardrail-badge ${state}`} role="img" aria-label={label}>
				<Icon size={15} aria-hidden="true" />
			</span>
		</Tooltip>
	);
}

function LogGuardrailDetails(props: { entry: LogEntry }) {
	const guards = logGuardrails(props.entry);
	if (!guards.length) return null;
	const keys = guardrailKeys(guards);
	const outcomes: Record<string, { label: string; description: string }> = {
		allow: {
			label: tr('llmOps.logs.guardrailOutcomeAllow'),
			description: tr('llmOps.logs.guardrailOutcomeAllowDescription')
		},
		reject: {
			label: tr('llmOps.logs.guardrailOutcomeReject'),
			description: tr('llmOps.logs.guardrailOutcomeRejectDescription')
		},
		mask: {
			label: tr('llmOps.logs.guardrailOutcomeMask'),
			description: tr('llmOps.logs.guardrailOutcomeMaskDescription')
		},
		audit: {
			label: tr('llmOps.logs.guardrailOutcomeAudit'),
			description: tr('llmOps.logs.guardrailOutcomeAuditDescription')
		},
		failOpen: {
			label: tr('llmOps.logs.guardrailOutcomeFailOpen'),
			description: tr('llmOps.logs.guardrailOutcomeFailOpenDescription')
		}
	};
	return (
		<section className="log-detail-section">
			<h4>{tr('nav.guardrails')}</h4>
			<div className="log-guardrail-list">
				{guards.map((guard, index) => {
					const action = String(guard.action ?? tr('llmOps.shared.unknown'));
					const outcome = outcomes[action];
					const state =
						action === 'reject'
							? 'rejected'
							: action === 'failOpen'
								? 'failed-open'
								: action === 'mask'
									? 'masked'
									: 'inactive';
					const Icon =
						action === 'reject' ? ShieldBan : action === 'mask' ? ShieldEllipsis : Shield;
					return (
						<div className="log-guardrail-result" key={keys[index]}>
							<span className={`log-guardrail-badge ${state}`}>
								<Icon size={18} aria-hidden="true" />
							</span>
							<div className="log-guardrail-context">
								<div className="log-guardrail-heading">
									<strong>{String(guard.guard ?? tr('llmOps.logs.guardrailDefaultName'))}</strong>
									<Tag className="log-op-chip">
										{guard.phase === 'request'
											? tr('llmOps.logs.guardrailPhaseRequest')
											: guard.phase === 'response'
												? tr('llmOps.logs.guardrailPhaseResponse')
												: String(guard.phase ?? tr('llmOps.logs.guardrailPhaseUnknown'))}
									</Tag>
									<Tag
										color={
											action === 'reject' ? 'error' : action === 'allow' ? 'success' : 'warning'
										}
									>
										{outcome?.label ?? action}
									</Tag>
								</div>
								{outcome ? <p>{outcome.description}</p> : null}
								{typeof guard.guardrailId === 'string' ? (
									<p>
										{renderSlots(tr('llmOps.logs.guardrailIdLabel', { id: slotToken('id') }), {
											id: <code>{guard.guardrailId}</code>
										})}
									</p>
								) : null}
							</div>
						</div>
					);
				})}
			</div>
		</section>
	);
}

function logStatusBad(entry: LogEntry) {
	return Boolean(entry.error || (entry.httpStatus ?? 0) >= 400);
}

function isModelDiscoveryLog(entry: LogEntry) {
	return entry.genAi.operationName === 'model_discovery';
}

function logRequestLine(entry: LogEntry) {
	const method = stringValue(attributeValue(entry.attributes, 'http.method')) ?? 'GET';
	const path = stringValue(attributeValue(entry.attributes, 'http.path')) ?? '';
	return `${method} ${path}`;
}

function ModelDiscoveryIcon() {
	return (
		<span className="provider-icon model-discovery-icon" aria-hidden="true">
			<List />
		</span>
	);
}

function LogModelCell(props: { entry: LogEntry }) {
	if (isModelDiscoveryLog(props.entry)) {
		return (
			<span className="log-model-cell">
				<ModelDiscoveryIcon />
				<span className="log-cell-lines">
					<span className="log-cell-primary">{tr('llmOps.logs.modelDiscovery')}</span>
					<span className="log-cell-secondary log-model-name">{logRequestLine(props.entry)}</span>
				</span>
			</span>
		);
	}
	const originalModel = originalModelForLog(props.entry);
	const requestModel = props.entry.genAi.requestModel ?? null;
	const responseModel = props.entry.genAi.responseModel ?? null;
	const primaryModel = originalModel ?? requestModel ?? tr('llmOps.logs.unknownModel');
	const resolvedModel = responseModel ?? requestModel;
	const showResolved = Boolean(resolvedModel && resolvedModel !== primaryModel);
	const operation = props.entry.genAi.operationName ?? 'chat';
	const provider = props.entry.genAi.providerName ?? null;
	return (
		<span className="log-model-cell">
			<ProviderIcon provider={providerIconName(provider)} />
			<span className="log-cell-lines">
				<span className="log-cell-primary log-model-name">{primaryModel}</span>
				<span className="log-cell-secondary">
					{operation !== 'chat' ? <Tag className="log-op-chip">{operation}</Tag> : null}
					<span className="log-meta-item log-provider-label">
						{provider ? providerDisplayName(provider) : tr('llmOps.shared.unknown')}
					</span>
					{showResolved ? (
						<span className="log-meta-item log-model-resolved">
							<ArrowRight size={11} />
							{resolvedModel}
						</span>
					) : null}
				</span>
			</span>
		</span>
	);
}

function logCacheReadTokens(entry: LogEntry) {
	return attributeNumber(entry.attributes, [
		'gen_ai.usage.cache_read.input_tokens',
		'cacheTokens',
		'cachedTokens',
		'cache_tokens',
		'cached_tokens'
	]);
}

function getLogColumns(): TableColumnsType<LogEntry> {
	return [
		{
			title: tr('llmOps.logs.columnTime'),
			key: 'time',
			onCell: () => ({ className: 'log-td-time' }),
			width: 132,
			render: (_, entry) => (
				<span className="log-cell-lines">
					<span className="log-cell-primary">{formatRelativeTime(entry.completedAt)}</span>
					<span className="log-cell-secondary">{formatDate(entry.completedAt)}</span>
				</span>
			)
		},
		{
			title: tr('llmOps.logs.columnStatus'),
			key: 'status',
			width: 88,
			align: 'center',
			render: (_, entry) => (
				<span className="log-status-indicators">
					<Tag className="log-status-pill" color={logStatusBad(entry) ? 'error' : 'success'}>
						{entry.httpStatus ?? tr('llmOps.logs.statusErrorShort')}
					</Tag>
					<LogGuardrailBadge entry={entry} />
				</span>
			)
		},
		{
			title: tr('llmOps.shared.model'),
			key: 'model',
			width: 300,
			render: (_, entry) => <LogModelCell entry={entry} />
		},
		{
			title: tr('llmOps.logs.columnPrompt'),
			key: 'prompt',
			render: (_, entry) => {
				const preview = logMessagePreview(entry);
				return (
					<span className={preview ? 'log-call-preview' : 'log-call-preview empty'}>
						{preview || '—'}
					</span>
				);
			}
		},
		{
			title: tr('llmOps.logs.columnTurn'),
			key: 'turn',
			width: 78,
			render: (_, entry) => <LogTurnBadge entry={entry} />
		},
		{
			title: tr('llmOps.logs.columnDuration'),
			key: 'duration',
			width: 74,
			align: 'right',
			className: 'log-td-num',
			render: (_, entry) => formatDuration(entry.durationMs)
		},
		{
			title: tr('llmOps.logs.columnIn'),
			key: 'in',
			width: 60,
			align: 'right',
			className: 'log-td-num',
			onCell: entry => ({
				title:
					entry.usage.inputTokens != null
						? tr('llmOps.logs.inputTokensTooltip', {
								formatted: formatNumber(entry.usage.inputTokens)
							})
						: undefined
			}),
			render: (_, entry) => formatCompactNumber(entry.usage.inputTokens)
		},
		{
			title: tr('llmOps.logs.columnOut'),
			key: 'out',
			width: 60,
			align: 'right',
			className: 'log-td-num',
			onCell: entry => ({
				title:
					entry.usage.outputTokens != null
						? tr('llmOps.logs.outputTokensTooltip', {
								formatted: formatNumber(entry.usage.outputTokens)
							})
						: undefined
			}),
			render: (_, entry) => formatCompactNumber(entry.usage.outputTokens)
		},
		{
			title: tr('llmOps.logs.columnCache'),
			key: 'cache',
			width: 64,
			align: 'right',
			className: 'log-td-num',
			onCell: entry => {
				const cacheRead = logCacheReadTokens(entry);
				return {
					title:
						cacheRead != null
							? tr('llmOps.logs.cachedInputTokensTooltip', {
									formatted: formatNumber(cacheRead)
								})
							: undefined
				};
			},
			render: (_, entry) => {
				const cacheRead = logCacheReadTokens(entry);
				const input = entry.usage.inputTokens;
				return cacheRead != null && cacheRead > 0 && input != null && input > 0
					? `${Math.min(Math.round((cacheRead / input) * 100), 100)}%`
					: '—';
			}
		},
		{
			title: tr('llmOps.shared.cost'),
			key: 'cost',
			width: 86,
			align: 'right',
			className: 'log-td-num',
			render: (_, entry) => <CostSummary entry={entry} />
		}
	];
}
type LogUsageDetail = {
	inputTokens?: number;
	outputTokens?: number;
	totalTokens?: number;
	cacheReadTokens?: number;
	cacheWriteTokens?: number;
	reasoningTokens?: number;
	inputAudioTokens?: number;
	outputAudioTokens?: number;
	timeToFirstTokenMs?: number;
	tokensPerSecond?: number;
	inputCost?: number;
	outputCost?: number;
	cacheReadCost?: number;
	cacheWriteCost?: number;
	reasoningCost?: number;
	inputAudioCost?: number;
	outputAudioCost?: number;
	totalCost?: number;
	costDigits: number;
};

function logUsageDetail(entry: LogEntry): LogUsageDetail {
	const a = entry.attributes;
	const inputTokens = entry.usage.inputTokens ?? attributeNumber(a, ['gen_ai.usage.input_tokens']);
	const outputTokens =
		entry.usage.outputTokens ?? attributeNumber(a, ['gen_ai.usage.output_tokens']);
	const totalTokens = entry.usage.totalTokens ?? attributeNumber(a, ['gen_ai.usage.total_tokens']);
	const timeToFirstToken = attributeNumber(a, ['agw.ai.time_to_first_token']);
	const timePerOutputToken = attributeNumber(a, ['agw.ai.time_per_output_token']);
	const costs = {
		inputCost: attributeNumber(a, ['agw.ai.usage.cost.input']),
		outputCost: attributeNumber(a, ['agw.ai.usage.cost.output']),
		cacheReadCost: attributeNumber(a, ['agw.ai.usage.cost.cacheRead']),
		cacheWriteCost: attributeNumber(a, ['agw.ai.usage.cost.cacheWrite']),
		reasoningCost: attributeNumber(a, ['agw.ai.usage.cost.reasoning']),
		inputAudioCost: attributeNumber(a, ['agw.ai.usage.cost.inputAudio']),
		outputAudioCost: attributeNumber(a, ['agw.ai.usage.cost.outputAudio']),
		totalCost: entry.cost ?? attributeNumber(a, ['agw.ai.usage.cost.total'])
	};
	const costDigits = Math.max(
		0,
		...Object.values(costs)
			.filter((cost): cost is number => cost != null && cost > 0)
			.map(costFractionDigits)
	);
	return {
		inputTokens,
		outputTokens,
		totalTokens,
		cacheReadTokens: attributeNumber(a, [
			'gen_ai.usage.cache_read.input_tokens',
			'cacheTokens',
			'cachedTokens',
			'cache_tokens',
			'cached_tokens'
		]),
		cacheWriteTokens: attributeNumber(a, ['gen_ai.usage.cache_creation.input_tokens']),
		reasoningTokens: attributeNumber(a, ['gen_ai.usage.reasoning_tokens']),
		inputAudioTokens: attributeNumber(a, ['gen_ai.usage.input_audio_tokens']),
		outputAudioTokens: attributeNumber(a, ['gen_ai.usage.output_audio_tokens']),
		timeToFirstTokenMs: timeToFirstToken != null ? timeToFirstToken * 1000 : undefined,
		tokensPerSecond:
			timePerOutputToken != null && timePerOutputToken > 0 ? 1 / timePerOutputToken : undefined,
		...costs,
		costDigits
	};
}

type LogDetailViewProps = {
	entry: LogEntry;
	promptLoggingEnabled: boolean;
	onOpenSettings?: () => void;
};

function LogDetailView(props: LogDetailViewProps) {
	return isModelDiscoveryLog(props.entry) ? (
		<ModelDiscoveryDetailView entry={props.entry} />
	) : (
		<LlmLogDetailView {...props} />
	);
}

function LogDetailHeader(props: { entry: LogEntry; icon: ReactNode; title: ReactNode }) {
	return (
		<>
			<div className="log-detail-top">
				<div className="log-detail-title">
					{props.icon}
					<div className="log-detail-title-text">
						<h3>{props.title}</h3>
						<div className="log-detail-id-row">
							<code>{props.entry.id}</code>
							<CopyButton value={props.entry.id} layout="icon" />
						</div>
					</div>
				</div>
				<Button icon={<Download size={15} />} onClick={() => downloadJson(props.entry)}>
					JSON
				</Button>
			</div>
			{props.entry.error ? (
				<StatusBanner state="bad" title={tr('llmOps.logs.gatewayError')}>
					{props.entry.error}
				</StatusBanner>
			) : null}
		</>
	);
}

function LogRawDetails(props: { entry: LogEntry }) {
	return (
		<details className="log-raw-details">
			<summary>{tr('llmOps.logs.rawLogJson')}</summary>
			<JsonBlock value={props.entry} />
		</details>
	);
}

function ModelDiscoveryDetailView(props: { entry: LogEntry }) {
	const identity = logIdentity(props.entry);
	const userAgent = stringValue(attributeValue(props.entry.attributes, 'user_agent.name'));
	return (
		<div className="log-detail-view">
			<LogDetailHeader
				entry={props.entry}
				icon={<ModelDiscoveryIcon />}
				title={
					<>
						{tr('llmOps.logs.modelDiscovery')}
						<span className="log-detail-title-sep">/</span>
						<span className="log-detail-title-model">{logRequestLine(props.entry)}</span>
					</>
				}
			/>
			<div className="log-stat-row">
				<LogStat
					label={tr('llmOps.logs.columnDuration')}
					value={formatDuration(props.entry.durationMs)}
				/>
				<LogStat
					label={tr('llmOps.logs.httpStatus')}
					value={String(props.entry.httpStatus ?? tr('common.notAvailable'))}
				/>
			</div>
			<section className="log-detail-section">
				<h4>{tr('llmOps.logs.request')}</h4>
				<div className="log-field-grid">
					{userAgent ? <LogField label={tr('llmOps.logs.client')} value={userAgent} /> : null}
					{identity.user ? (
						<LogField label={tr('llmOps.shared.user')} value={identity.user} />
					) : null}
					{identity.group ? (
						<LogField label={tr('llmOps.shared.group')} value={identity.group} />
					) : null}
					<LogField
						label={tr('llmOps.logs.completed')}
						value={formatDate(props.entry.completedAt)}
					/>
				</div>
			</section>
			<LogRawDetails entry={props.entry} />
		</div>
	);
}

function LlmLogDetailView(props: LogDetailViewProps) {
	const messages = logConversation(props.entry);
	const messageKeys = contentKeys(messages.map(message => message.role));
	const trajectory = trajectoryEvents(messages);
	const conversationRef = useRef<HTMLDetailsElement>(null);
	const usage = logUsageDetail(props.entry);
	const identity = logIdentity(props.entry);
	const provider = props.entry.genAi.providerName ?? null;
	const original = originalModelForLog(props.entry);
	const request = props.entry.genAi.requestModel ?? null;
	const response = props.entry.genAi.responseModel ?? null;
	const primaryModel = original ?? request ?? tr('llmOps.logs.unknownModel');
	const hasRouting =
		(original != null && request != null && original !== request) ||
		(response != null && request != null && response !== request);
	const userAgent = stringValue(attributeValue(props.entry.attributes, 'user_agent.name'));
	const trajectoryAnchors = trajectory.map(event => event.anchorId).join('|');

	function jumpToConversation(anchorId: string) {
		if (conversationRef.current) conversationRef.current.open = true;
		window.requestAnimationFrame(() => {
			document.getElementById(anchorId)?.scrollIntoView({ behavior: 'smooth', block: 'center' });
			const hash = `#${anchorId}`;
			if (window.location.hash !== hash) window.history.pushState(null, '', hash);
		});
	}

	useEffect(() => {
		const anchorId = decodeURIComponent(window.location.hash.slice(1));
		if (!anchorId || !trajectoryAnchors.split('|').includes(anchorId)) return;
		if (conversationRef.current) conversationRef.current.open = true;
		const frame = window.requestAnimationFrame(() => {
			document.getElementById(anchorId)?.scrollIntoView({ block: 'center' });
		});
		return () => window.cancelAnimationFrame(frame);
	}, [trajectoryAnchors]);

	return (
		<div className="log-detail-view">
			<LogDetailHeader
				entry={props.entry}
				icon={<ProviderIcon provider={providerIconName(provider)} />}
				title={
					<>
						{provider ? providerDisplayName(provider) : tr('llmOps.shared.unknown')}
						<span className="log-detail-title-sep">/</span>
						<span className="log-detail-title-model">{primaryModel}</span>
					</>
				}
			/>

			<div className="log-stat-row">
				<LogStat
					label={tr('llmOps.logs.columnDuration')}
					value={formatDuration(props.entry.durationMs)}
				/>
				{usage.timeToFirstTokenMs != null ? (
					<LogStat
						label={tr('llmOps.logs.firstToken')}
						value={formatDuration(usage.timeToFirstTokenMs)}
					/>
				) : null}
				{usage.tokensPerSecond != null ? (
					<LogStat
						label={tr('llmOps.logs.speed')}
						value={tr('llmOps.logs.speedValue', {
							speed: formatNumber(Math.round(usage.tokensPerSecond))
						})}
					/>
				) : null}
				<LogStat
					label={tr('llmOps.shared.tokens')}
					value={
						usage.totalTokens != null ? formatNumber(usage.totalTokens) : tr('common.notAvailable')
					}
				/>
				{usage.cacheReadTokens != null && usage.inputTokens != null && usage.inputTokens > 0 ? (
					<LogStat
						label={tr('llmOps.logs.cacheHit')}
						value={`${Math.min(
							Math.round((usage.cacheReadTokens / usage.inputTokens) * 100),
							100
						)}%`}
					/>
				) : null}
				<LogStat
					label={tr('llmOps.shared.cost')}
					value={
						usage.totalCost != null && usage.totalCost > 0
							? formatCost(usage.totalCost, usage.costDigits)
							: tr('common.notAvailable')
					}
				/>
			</div>

			{trajectory.length ? <LogTrajectory events={trajectory} onJump={jumpToConversation} /> : null}

			<div className="log-detail-grid">
				<section className="log-detail-section">
					<h4>{tr('llmOps.logs.request')}</h4>
					{hasRouting ? (
						<div className="model-route">
							<ModelRouteStep
								label={tr('llmOps.logs.clientRequested')}
								value={original ?? request ?? tr('common.notAvailable')}
							/>
							<ModelRouteStep
								label={tr('llmOps.logs.gatewaySent')}
								value={request ?? tr('common.notAvailable')}
							/>
							<ModelRouteStep
								label={tr('llmOps.logs.providerReturned')}
								value={response ?? tr('common.notAvailable')}
								last
							/>
						</div>
					) : null}
					<div className="log-field-grid">
						{!hasRouting ? (
							<LogField label={tr('llmOps.shared.model')} value={primaryModel} mono />
						) : null}
						<LogField
							label={tr('llmOps.shared.provider')}
							value={provider ? providerDisplayName(provider) : tr('llmOps.shared.unknown')}
						/>
						<LogField
							label={tr('llmOps.logs.operation')}
							value={props.entry.genAi.operationName ?? tr('llmOps.shared.unknown')}
						/>
						<LogField
							label={tr('llmOps.logs.httpStatus')}
							value={String(props.entry.httpStatus ?? tr('common.notAvailable'))}
						/>
						{userAgent ? <LogField label={tr('llmOps.logs.client')} value={userAgent} /> : null}
						{identity.user ? (
							<LogField label={tr('llmOps.shared.user')} value={identity.user} />
						) : null}
						{identity.group ? (
							<LogField label={tr('llmOps.shared.group')} value={identity.group} />
						) : null}
						<LogField
							label={tr('llmOps.logs.completed')}
							value={formatDate(props.entry.completedAt)}
						/>
					</div>
				</section>
				<section className="log-detail-section">
					<h4>{tr('llmOps.logs.usage')}</h4>
					<LogUsagePanel usage={usage} />
				</section>
			</div>

			<LogGuardrailDetails entry={props.entry} />

			{messages.length ? (
				<details className="log-conversation" ref={conversationRef}>
					<summary>
						<ChevronRight className="log-conversation-chevron" size={15} />
						<span className="log-conversation-title">{tr('llmOps.logs.conversation')}</span>
						<span className="log-conversation-count">
							{tr('llmOps.logs.messageCount', {
								count: messages.length,
								formatted: formatNumber(messages.length)
							})}
						</span>
					</summary>
					<div className="log-thread">
						{messages.map((message, index) => (
							<LogMessageView
								events={trajectory.filter(event => event.messageIndex === index)}
								message={message}
								key={messageKeys[index]}
							/>
						))}
					</div>
				</details>
			) : props.promptLoggingEnabled ? (
				<StatusBanner state="info" title={tr('llmOps.logs.noPromptContentTitle')}>
					{tr('llmOps.logs.noPromptContentBody')}
				</StatusBanner>
			) : (
				<StatusBanner state="info" title={tr('llmOps.logs.promptLoggingOffTitle')}>
					{renderSlots(
						tr('llmOps.logs.promptLoggingOffBody', {
							settingsLink: slotToken('settingsLink')
						}),
						{
							settingsLink: props.onOpenSettings ? (
								<Button type="link" className="inline-link-button" onClick={props.onOpenSettings}>
									{tr('llmOps.logs.logSettingsLink')}
								</Button>
							) : (
								tr('llmOps.logs.logSettingsLink')
							)
						}
					)}
				</StatusBanner>
			)}

			<LogRawDetails entry={props.entry} />
		</div>
	);
}

type TrajectoryLane = 'input' | 'model' | 'tool-call' | 'tool-result';

type TrajectoryEvent = {
	lane: TrajectoryLane;
	label: string;
	approxTokens: number;
	anchorId: string;
	messageIndex: number;
	partIndex?: number;
	system?: boolean;
};

function getTrajectoryLanes(): Array<{ lane: TrajectoryLane; label: string }> {
	return [
		{ lane: 'input', label: tr('llmOps.logs.trajectoryLaneInput') },
		{ lane: 'model', label: tr('llmOps.logs.trajectoryLaneModel') },
		{ lane: 'tool-call', label: tr('llmOps.shared.toolCall') },
		{ lane: 'tool-result', label: tr('llmOps.shared.toolResult') }
	];
}

function LogTrajectory(props: { events: TrajectoryEvent[]; onJump: (anchorId: string) => void }) {
	const [selected, setSelected] = useState<number | null>(null);
	if (!props.events.length) return null;

	const selectedEvent = selected == null ? null : props.events[selected];
	const chartStyle = {
		minWidth: `${Math.max(420, props.events.length * 24 + 92)}px`
	};
	const trackStyle = {
		gridTemplateColumns: props.events
			.map(event => `minmax(14px, ${event.approxTokens}fr)`)
			.join(' ')
	};

	return (
		<section className="log-trajectory" aria-labelledby="log-trajectory-title">
			<div className="log-trajectory-header">
				<h3 id="log-trajectory-title">{tr('llmOps.logs.trajectoryTitle')}</h3>
				<span>
					{tr('llmOps.logs.stepCount', {
						count: props.events.length,
						formatted: formatNumber(props.events.length)
					})}
				</span>
			</div>
			<div className="log-trajectory-scroll">
				<div className="log-trajectory-chart" style={chartStyle}>
					{getTrajectoryLanes().map(({ lane, label }) => (
						<div className="log-trajectory-row" key={lane}>
							<span className="log-trajectory-label">{label}</span>
							<div className="log-trajectory-track" style={trackStyle}>
								{props.events.map((event, index) =>
									event.lane === lane ? (
										<Button
											type="text"
											aria-label={tr('llmOps.logs.trajectoryStepAriaLabel', {
												step: index + 1,
												label: event.label
											})}
											aria-pressed={selected === index}
											className={`log-trajectory-bar ${lane}${event.system ? ' system' : ''}${selected === index ? ' selected' : ''}`}
											key={`${lane}-${event.anchorId}`}
											// Inline so antd's text-button hover fill can't replace the lane colour.
											style={{
												background: `var(--log-step-${event.system ? 'system' : lane})`
											}}
											title={tr('llmOps.logs.trajectoryStepAriaLabel', {
												step: index + 1,
												label: event.label
											})}
											onClick={() => setSelected(current => (current === index ? null : index))}
											onDoubleClick={() => {
												setSelected(index);
												props.onJump(event.anchorId);
											}}
										/>
									) : (
										<span
											aria-hidden="true"
											className="log-trajectory-gap"
											key={`${lane}-${event.anchorId}`}
										/>
									)
								)}
							</div>
						</div>
					))}
				</div>
			</div>
			<div className="log-trajectory-caption" aria-live="polite">
				<span>
					{selected != null && selectedEvent
						? tr('llmOps.logs.trajectoryCaptionSelected', {
								step: selected + 1,
								label: selectedEvent.label
							})
						: tr('llmOps.logs.trajectoryCaptionDefault')}
				</span>
				{selectedEvent ? (
					<a
						href={`#${selectedEvent.anchorId}`}
						onClick={event => {
							event.preventDefault();
							props.onJump(selectedEvent.anchorId);
						}}
					>
						{tr('llmOps.logs.jumpToConversation')}
					</a>
				) : null}
			</div>
		</section>
	);
}

function trajectoryEvents(messages: RenderedLogMessage[]): TrajectoryEvent[] {
	const events: Array<Omit<TrajectoryEvent, 'anchorId'>> = [];
	for (const [messageIndex, message] of messages.entries()) {
		if (message.parts) {
			for (const [partIndex, part] of message.parts.entries()) {
				const base = { messageIndex, partIndex };
				switch (part.type) {
					case 'text': {
						if (!part.text.trim()) break;
						const model = message.role === 'assistant';
						events.push({
							...base,
							lane: model ? 'model' : 'input',
							label: trajectoryMessageLabel(
								model
									? tr('llmOps.logs.trajectoryLaneModel')
									: message.role === 'system'
										? tr('llmOps.logs.roleSystem')
										: tr('llmOps.logs.roleUser'),
								part.text
							),
							approxTokens: approximateTokenCount(part.text),
							system: message.role === 'system'
						});
						break;
					}
					case 'toolCall':
						events.push({
							...base,
							lane: 'tool-call',
							label: tr('llmOps.logs.trajectoryToolCallLabel', { name: part.name }),
							approxTokens: approximateTokenCount(
								`${part.name}\n${trajectoryValueText(part.arguments)}`
							)
						});
						break;
					case 'toolResult':
						events.push({
							...base,
							lane: 'tool-result',
							label: tr('llmOps.logs.trajectoryToolResultLabel', {
								name: part.name ?? tr('llmOps.shared.unknown')
							}),
							approxTokens: approximateTokenCount(trajectoryValueText(part.content))
						});
						break;
					case 'reasoning':
						// Encrypted reasoning size is not a meaningful token estimate.
						break;
				}
			}
			continue;
		}

		if (message.role === 'assistant') {
			if (message.content.trim()) {
				events.push({
					lane: 'model',
					label: trajectoryMessageLabel(tr('llmOps.logs.trajectoryLaneModel'), message.content),
					approxTokens: approximateTokenCount(message.content),
					messageIndex
				});
			}
			for (const call of message.toolCalls ?? []) {
				events.push({
					lane: 'tool-call',
					label: tr('llmOps.logs.trajectoryToolCallLabel', { name: call.name }),
					approxTokens: approximateTokenCount(
						`${call.name}\n${trajectoryValueText(call.arguments)}`
					),
					messageIndex
				});
			}
		} else if (message.role === 'tool') {
			events.push({
				lane: 'tool-result',
				label: tr('llmOps.logs.trajectoryToolResultLabel', {
					name: message.name ?? tr('llmOps.shared.unknown')
				}),
				approxTokens: approximateTokenCount(message.content),
				messageIndex
			});
		} else if (message.content.trim()) {
			events.push({
				lane: 'input',
				label: trajectoryMessageLabel(
					message.role === 'system' ? tr('llmOps.logs.roleSystem') : tr('llmOps.logs.roleUser'),
					message.content
				),
				approxTokens: approximateTokenCount(message.content),
				messageIndex,
				system: message.role === 'system'
			});
		}
	}
	return events.map((event, index) => ({
		...event,
		anchorId: `conversation-step-${index + 1}`
	}));
}

function approximateTokenCount(text: string) {
	return Math.max(1, Math.ceil(text.length / 4));
}

function trajectoryValueText(value: unknown) {
	if (value === undefined || value === null) return '';
	if (typeof value === 'string') return value;
	try {
		return JSON.stringify(value);
	} catch {
		return String(value);
	}
}

function trajectoryMessageLabel(prefix: string, content: string) {
	const compact = content.replace(/\s+/g, ' ').trim();
	if (!compact) return prefix;
	const preview = compact.length > 64 ? `${compact.slice(0, 61)}...` : compact;
	return tr('llmOps.logs.trajectoryMessageLabel', { prefix, preview });
}

function LogStat(props: { label: string; value: string; sub?: string }) {
	return (
		<div className="log-stat">
			<span className="log-stat-label">{props.label}</span>
			<span className="log-stat-value">{props.value}</span>
			{props.sub ? <span className="log-stat-sub">{props.sub}</span> : null}
		</div>
	);
}

function LogField(props: { label: string; value: string; mono?: boolean }) {
	return (
		<div className="log-field">
			<span className="log-field-label">{props.label}</span>
			<span className={props.mono ? 'log-field-value mono' : 'log-field-value'}>{props.value}</span>
		</div>
	);
}

function ModelRouteStep(props: { label: string; value: string; last?: boolean }) {
	return (
		<div className={props.last ? 'model-route-step last' : 'model-route-step'}>
			<span className="model-route-marker" aria-hidden="true" />
			<span className="model-route-label">{props.label}</span>
			<code className="model-route-value">{props.value}</code>
		</div>
	);
}

function LogUsagePanel(props: { usage: LogUsageDetail }) {
	const usage = props.usage;
	const { inputTokens, outputTokens } = usage;
	const inputBreakdown =
		usage.inputTokens != null
			? splitInputTokens(
					usage.inputTokens,
					usage.cacheReadTokens,
					usage.cacheWriteTokens,
					usage.inputAudioTokens
				)
			: null;
	const outputBreakdownUnavailable =
		(usage.reasoningTokens == null && Boolean(usage.reasoningCost)) ||
		(usage.outputAudioTokens == null && Boolean(usage.outputAudioCost));
	const outputBreakdown =
		usage.outputTokens != null && !outputBreakdownUnavailable
			? splitOutputTokens(usage.outputTokens, usage.reasoningTokens, usage.outputAudioTokens)
			: null;
	const showBar = inputTokens != null && outputTokens != null && inputTokens + outputTokens > 0;
	const showCostBar = [
		usage.inputCost,
		usage.cacheReadCost,
		usage.cacheWriteCost,
		usage.inputAudioCost,
		usage.outputCost,
		usage.reasoningCost,
		usage.outputAudioCost
	].some(cost => cost != null && cost > 0);
	const allRows: Array<{
		id: string;
		alwaysShow?: boolean;
		label: string;
		swatch?: 'input' | 'output' | 'reasoning' | 'audio' | 'cache-read' | 'cache-write';
		tokens?: number | null;
		cost?: number | null;
		kind?: 'input-group' | 'input-detail' | 'output-group' | 'output-detail';
	}> = [
		{
			id: 'input',
			alwaysShow: true,
			label: tr('llmOps.logs.usageInput'),
			kind: 'input-group'
		},
		{
			id: 'uncached',
			alwaysShow: true,
			label: tr('llmOps.logs.usageUncached'),
			swatch: 'input',
			tokens: inputBreakdown?.uncached,
			cost: usage.inputCost,
			kind: 'input-detail'
		},
		{
			id: 'cache-write',
			label: tr('llmOps.logs.usageCacheWrite'),
			swatch: 'cache-write',
			tokens: inputBreakdown?.cacheWrite ?? usage.cacheWriteTokens,
			cost: usage.cacheWriteCost,
			kind: 'input-detail'
		},
		{
			id: 'cache-read',
			label: tr('llmOps.logs.usageCacheRead'),
			swatch: 'cache-read',
			tokens: inputBreakdown?.cacheRead ?? usage.cacheReadTokens,
			cost: usage.cacheReadCost,
			kind: 'input-detail'
		},
		{
			id: 'input-audio',
			label: tr('llmOps.logs.usageAudio'),
			swatch: 'audio',
			tokens: inputBreakdown?.audio ?? usage.inputAudioTokens,
			cost: usage.inputAudioCost,
			kind: 'input-detail'
		},
		{
			id: 'output',
			alwaysShow: true,
			label: tr('llmOps.logs.usageOutput'),
			kind: 'output-group'
		},
		{
			id: 'reported-total',
			label: tr('llmOps.logs.usageReportedTotal'),
			tokens: outputBreakdownUnavailable ? usage.outputTokens : undefined,
			kind: 'output-detail'
		},
		{
			id: 'generated',
			alwaysShow: true,
			label: tr('llmOps.logs.usageGenerated'),
			swatch: 'output',
			tokens: outputBreakdown?.generated,
			cost: usage.outputCost,
			kind: 'output-detail'
		},
		{
			id: 'reasoning',
			label: tr('llmOps.logs.usageReasoning'),
			swatch: 'reasoning',
			tokens: outputBreakdown?.reasoning ?? usage.reasoningTokens,
			cost: usage.reasoningCost,
			kind: 'output-detail'
		},
		{
			id: 'output-audio',
			label: tr('llmOps.logs.usageAudio'),
			swatch: 'audio',
			tokens: outputBreakdown?.audio ?? usage.outputAudioTokens,
			cost: usage.outputAudioCost,
			kind: 'output-detail'
		}
	];
	const rows = allRows.filter(row => row.alwaysShow || Boolean(row.tokens) || Boolean(row.cost));
	return (
		<div className="log-usage">
			{showBar || showCostBar ? (
				<div className="log-usage-bars">
					{showBar ? (
						<div className="log-usage-bar-row">
							<span className="log-usage-bar-label">{tr('llmOps.shared.tokens')}</span>
							<TokenBar
								input={inputTokens}
								output={outputTokens}
								cacheRead={usage.cacheReadTokens ?? undefined}
								cacheWrite={usage.cacheWriteTokens ?? undefined}
								inputAudio={usage.inputAudioTokens ?? undefined}
								reasoning={usage.reasoningTokens ?? undefined}
								outputAudio={usage.outputAudioTokens ?? undefined}
								splitOutput={!outputBreakdownUnavailable}
							/>
						</div>
					) : null}
					{showCostBar ? (
						<div className="log-usage-bar-row">
							<span className="log-usage-bar-label">{tr('llmOps.shared.cost')}</span>
							<CostBar usage={usage} />
						</div>
					) : null}
				</div>
			) : null}
			<div className="log-usage-table">
				<div className="log-usage-row head">
					<span />
					<span>{tr('llmOps.shared.tokens')}</span>
					<span>{tr('llmOps.shared.cost')}</span>
				</div>
				{rows.map(row => (
					<div
						className={`log-usage-row${row.kind ? ` ${row.kind}` : ''}`}
						key={`${row.kind ?? 'other'}-${row.id}`}
					>
						<span className="log-usage-label">
							{row.swatch ? (
								<span className={`log-usage-swatch ${row.swatch}`} aria-hidden="true" />
							) : null}
							{row.label}
						</span>
						<span className="log-usage-tokens">
							{row.tokens != null ? formatNumber(row.tokens) : ''}
						</span>
						<span className="log-usage-cost">
							{row.cost != null && row.cost > 0 ? formatCost(row.cost, usage.costDigits) : ''}
						</span>
					</div>
				))}
				<div className="log-usage-row total">
					<span className="log-usage-label">{tr('llmOps.logs.usageTotal')}</span>
					<span className="log-usage-tokens">
						{usage.totalTokens != null ? formatNumber(usage.totalTokens) : ''}
					</span>
					<span className="log-usage-cost">
						{usage.totalCost != null && usage.totalCost > 0
							? formatCost(usage.totalCost, usage.costDigits)
							: ''}
					</span>
				</div>
			</div>
		</div>
	);
}

function logRoleLabel(role: RenderedLogMessage['role']) {
	if (role === 'system') return tr('llmOps.logs.roleSystem');
	if (role === 'user') return tr('llmOps.logs.roleUser');
	if (role === 'assistant') return tr('llmOps.logs.roleAssistant');
	return tr('llmOps.logs.roleTool');
}

function LogMessageView(props: { message: RenderedLogMessage; events: TrajectoryEvent[] }) {
	const message = props.message;
	const content = message.content;
	const isSystem = message.role === 'system';
	const collapsible = content.length > (isSystem ? 280 : 2000);
	const [collapsed, setCollapsed] = useState(collapsible);
	const hasToolCalls = Boolean(message.toolCalls?.length);
	const hasToolResults = Boolean(message.toolResults?.length);
	const hasReasoning = Boolean(message.reasoning?.length);
	const copyValue =
		message.parts || hasToolCalls || hasToolResults || hasReasoning
			? serializeLogMessage(message)
			: content;
	const messageAnchor = props.events.find(
		event => event.partIndex == null && event.lane !== 'tool-call'
	)?.anchorId;
	const toolCallEvents = props.events.filter(
		event => event.partIndex == null && event.lane === 'tool-call'
	);
	const partKeys = contentKeys(message.parts?.map(part => part.type) ?? []);
	const toolCallKeys = contentKeys(message.toolCalls?.map(call => call.name) ?? []);
	const toolResultKeys = contentKeys(
		message.toolResults?.map(result => result.id ?? result.name ?? 'result') ?? []
	);
	// Keyed by item ID, never by content: encrypted reasoning can be large.
	const reasoningKeys = contentKeys(
		message.reasoning?.map(reasoning => {
			const id = (reasoning as { id?: unknown } | null)?.id;
			return typeof id === 'string' ? id : 'reasoning';
		}) ?? []
	);
	const collapseToggle = collapsible ? (
		<Button
			type="text"
			size="small"
			className="log-msg-toggle"
			icon={collapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
			onClick={() => setCollapsed(current => !current)}
		>
			{collapsed
				? tr('llmOps.logs.showAllChars', { formatted: formatNumber(content.length) })
				: tr('llmOps.logs.collapse')}
		</Button>
	) : null;

	return (
		<article className={`log-msg ${message.role}`} id={messageAnchor}>
			<header className="log-msg-header">
				<span className="log-msg-role">{logRoleLabel(message.role)}</span>
				{message.role === 'tool' && message.name ? (
					<code className="log-msg-name">{message.name}</code>
				) : null}
				{copyValue ? (
					<span className="log-msg-meta">
						{tr('llmOps.logs.charCount', { formatted: formatNumber(copyValue.length) })}
					</span>
				) : null}
				{copyValue ? <CopyButton value={copyValue} layout="icon" /> : null}
			</header>
			<div className="log-msg-body">
				{message.parts ? (
					<>
						{message.parts.map((part, index) => (
							<LogMessagePartView
								anchorId={props.events.find(event => event.partIndex === index)?.anchorId}
								part={part}
								collapsed={part.type === 'text' && collapsed}
								key={partKeys[index]}
							/>
						))}
						{collapseToggle}
					</>
				) : message.role === 'tool' && !hasToolResults ? (
					<LogToolBlock
						kind="result"
						name={message.name ?? tr('llmOps.shared.unknown')}
						value={content}
					/>
				) : content ? (
					<>
						<LogMarkdown content={content} collapsed={collapsed} />
						{collapseToggle}
					</>
				) : null}
				{!message.parts && hasToolCalls
					? message.toolCalls?.map((call, index) => (
							<LogToolBlock
								anchorId={toolCallEvents[index]?.anchorId}
								kind="call"
								name={call.name}
								value={call.arguments}
								key={toolCallKeys[index]}
							/>
						))
					: null}
				{!message.parts && hasToolResults
					? message.toolResults?.map((result, index) => (
							<LogToolBlock
								kind="result"
								name={result.name ?? tr('llmOps.shared.unknown')}
								value={result.content}
								isError={result.isError}
								key={toolResultKeys[index]}
							/>
						))
					: null}
				{!message.parts && hasReasoning
					? message.reasoning?.map((reasoning, index) => (
							<LogReasoningBlock content={reasoning} key={reasoningKeys[index]} />
						))
					: null}
				{!content && !hasToolCalls && !hasToolResults && !hasReasoning ? (
					<span className="log-msg-empty">{tr('llmOps.logs.emptyMessage')}</span>
				) : null}
			</div>
		</article>
	);
}

function LogMessagePartView(props: {
	part: RenderedLogMessagePart;
	collapsed: boolean;
	anchorId?: string;
}) {
	const part = props.part;
	switch (part.type) {
		case 'text':
			return part.text ? (
				<LogMarkdown content={part.text} collapsed={props.collapsed} anchorId={props.anchorId} />
			) : null;
		case 'toolCall':
			return (
				<LogToolBlock
					anchorId={props.anchorId}
					kind="call"
					name={part.name}
					value={part.arguments}
				/>
			);
		case 'toolResult':
			return (
				<LogToolBlock
					anchorId={props.anchorId}
					kind="result"
					name={part.name ?? tr('llmOps.shared.unknown')}
					value={part.content}
					isError={part.isError}
				/>
			);
		case 'reasoning':
			return <LogReasoningBlock content={part.content} />;
	}
}

function LogReasoningBlock(props: { content: unknown }) {
	return (
		<LogToolBlock kind="reasoning" name="reasoning" value={reasoningDisplayText(props.content)} />
	);
}

function reasoningDisplayText(content: unknown) {
	if (!content || typeof content !== 'object') {
		return typeof content === 'string' && content.trim()
			? content
			: tr('llmOps.logs.reasoningDetailsUnavailable');
	}
	const record = content as Record<string, unknown>;
	const summary = reasoningSummaryText(record.summary);
	if (summary) return summary;

	const encrypted = record.encrypted_content ?? record.encryptedContent;
	if (typeof encrypted !== 'string' || !encrypted)
		return tr('llmOps.logs.reasoningDetailsUnavailable');
	const bytes = decodedBase64UrlLength(encrypted);
	return bytes == null
		? tr('llmOps.logs.encrypted')
		: tr('llmOps.logs.encryptedBytes', { bytes: formatNumber(bytes) });
}

function reasoningSummaryText(value: unknown): string {
	if (typeof value === 'string') return value.trim();
	if (Array.isArray(value)) return value.map(reasoningSummaryText).filter(Boolean).join('\n');
	if (!value || typeof value !== 'object') return '';
	const record = value as Record<string, unknown>;
	return reasoningSummaryText(record.text ?? record.content);
}

function decodedBase64UrlLength(value: string) {
	if (!/^[A-Za-z0-9_-]+={0,2}$/.test(value)) return null;
	const unpadded = value.replace(/=+$/, '');
	if (unpadded.length % 4 === 1) return null;
	const padded = unpadded
		.replaceAll('-', '+')
		.replaceAll('_', '/')
		.padEnd(unpadded.length + ((4 - (unpadded.length % 4)) % 4), '=');
	try {
		return atob(padded).length;
	} catch {
		return null;
	}
}

function serializeLogMessage(message: RenderedLogMessage) {
	return (
		JSON.stringify(
			{
				role: message.role,
				...(message.parts
					? { parts: message.parts }
					: {
							...(message.content ? { content: message.content } : {}),
							...(message.toolCalls?.length ? { toolCalls: message.toolCalls } : {}),
							...(message.toolResults?.length ? { toolResults: message.toolResults } : {}),
							...(message.reasoning?.length ? { reasoning: message.reasoning } : {})
						})
			},
			null,
			2
		) ?? ''
	);
}

function createLogMarkdownRenderer(imagePlaceholder: string) {
	const renderer = new marked.Renderer();
	renderer.html = ({ text }) => escapeLogMarkdownHtml(text).replaceAll('\n', '<br>');
	renderer.link = ({ text }) => escapeLogMarkdownHtml(text);
	renderer.image = ({ text }) =>
		text ? tr('llmOps.logs.imageAlt', { text: escapeLogMarkdownHtml(text) }) : imagePlaceholder;
	return renderer;
}

const LOG_MARKDOWN_TAGS = [
	'blockquote',
	'br',
	'code',
	'del',
	'em',
	'h1',
	'h2',
	'h3',
	'h4',
	'h5',
	'h6',
	'hr',
	'li',
	'ol',
	'p',
	'pre',
	'strong',
	'table',
	'tbody',
	'td',
	'th',
	'thead',
	'tr',
	'ul'
];

function escapeLogMarkdownHtml(value: string) {
	return value
		.replaceAll('&', '&amp;')
		.replaceAll('<', '&lt;')
		.replaceAll('>', '&gt;')
		.replaceAll('"', '&quot;')
		.replaceAll("'", '&#39;');
}

function LogMarkdown(props: { content: string; collapsed: boolean; anchorId?: string }) {
	const ref = useRef<HTMLDivElement>(null);
	const imagePlaceholder = tr('llmOps.logs.imagePlaceholder');
	// Keep this div empty in JSX so React leaves the sanitized content alone.
	useLayoutEffect(() => {
		ref.current?.replaceChildren(
			DOMPurify.sanitize(
				marked.parse(props.content, {
					async: false,
					breaks: true,
					gfm: true,
					renderer: createLogMarkdownRenderer(imagePlaceholder)
				}) as string,
				{
					ALLOWED_ATTR: [],
					ALLOWED_TAGS: LOG_MARKDOWN_TAGS,
					RETURN_DOM_FRAGMENT: true
				}
			)
		);
	}, [props.content, imagePlaceholder]);
	return (
		<div
			className={`log-msg-content log-markdown${props.collapsed ? ' collapsed' : ''}`}
			id={props.anchorId}
			ref={ref}
		/>
	);
}

function LogToolBlock(props: {
	kind: 'call' | 'result' | 'reasoning';
	name: string;
	anchorId?: string;
	value?: unknown;
	isError?: boolean;
}) {
	const [open, setOpen] = useState(false);
	const isCall = props.kind === 'call';
	const summary = summarizeLogValue(props.value);
	const parsedResult =
		props.kind === 'result' && typeof props.value === 'string'
			? (() => {
					try {
						return JSON.parse(props.value) as unknown;
					} catch {
						return null;
					}
				})()
			: null;
	const copyValue = summary;
	return (
		<div
			className={`log-tool-block ${props.kind}${props.isError ? ' error' : ''}${open ? ' open' : ''}`}
			id={props.anchorId}
		>
			<div className="log-tool-head">
				<Button
					type="text"
					className="log-tool-toggle"
					aria-expanded={open}
					onClick={() => setOpen(current => !current)}
				>
					{isCall ? <Wrench size={13} /> : <Braces size={13} />}
					<span className="log-tool-kind">
						{isCall
							? tr('llmOps.logs.toolBlockCall')
							: props.kind === 'reasoning'
								? tr('llmOps.logs.toolBlockReasoning')
								: tr('llmOps.logs.toolBlockResult')}
					</span>
					{props.kind !== 'reasoning' ? <code className="log-tool-name">{props.name}</code> : null}
					{!open ? (
						<span className="log-tool-summary">
							{summary || (isCall ? tr('llmOps.logs.noArgs') : tr('llmOps.logs.emptyResult'))}
						</span>
					) : null}
					<ChevronDown className="log-tool-chevron" size={14} />
				</Button>
				{copyValue ? <CopyButton value={copyValue} layout="icon" /> : null}
			</div>
			{open ? (
				<div className="log-tool-body">
					{typeof props.value === 'string' && parsedResult == null ? (
						<pre className="log-tool-text">{props.value || tr('llmOps.logs.emptyResult')}</pre>
					) : parsedResult != null ? (
						<JsonBlock value={parsedResult} />
					) : props.value != null ? (
						<JsonBlock value={props.value} />
					) : (
						<pre className="log-tool-text">
							{isCall ? tr('llmOps.shared.noArguments') : tr('llmOps.logs.emptyResult')}
						</pre>
					)}
				</div>
			) : null}
		</div>
	);
}

function logConversation(entry: LogEntry): RenderedLogMessage[] {
	const prompt = payloadValue(entry, 'gen_ai.prompt', 'requestPrompt');
	const completion = payloadValue(entry, 'gen_ai.completion', 'responseCompletion');
	return [...messagesFromPrompt(prompt), ...messagesFromCompletion(completion)];
}

function payloadValue(
	entry: LogEntry,
	attributeKey: string,
	payloadKey: 'requestPrompt' | 'responseCompletion'
) {
	const attribute = attributeValue(entry.attributes, attributeKey);
	if (attribute !== undefined && attribute !== null) return parseMaybeJson(attribute);
	return parseMaybeJson(entry.payload?.[payloadKey]);
}

function attributeValue(attributes: unknown, key: string): unknown {
	if (!attributes || typeof attributes !== 'object') return undefined;
	const record = attributes as Record<string, unknown>;
	if (key in record) return record[key];
	const parts = key.split('.');
	let current: unknown = record;
	for (const part of parts) {
		if (!current || typeof current !== 'object') return undefined;
		current = (current as Record<string, unknown>)[part];
	}
	return current;
}

function parseMaybeJson(value: unknown): unknown {
	if (typeof value !== 'string') return value;
	const trimmed = value.trim();
	if (!trimmed) return '';
	if (!/^[{["]/.test(trimmed)) return value;
	try {
		return JSON.parse(trimmed) as unknown;
	} catch {
		return value;
	}
}

function messagesFromPrompt(value: unknown): RenderedLogMessage[] {
	if (!value) return [];
	if (Array.isArray(value)) return value.flatMap(messageFromUnknown);
	if (typeof value === 'object') {
		const record = value as Record<string, unknown>;
		if (Array.isArray(record.messages)) return record.messages.flatMap(messageFromUnknown);
		if (Array.isArray(record.contents)) return record.contents.flatMap(messageFromUnknown);
		if (record.prompt !== undefined) return [{ role: 'user', content: contentText(record.prompt) }];
	}
	return [{ role: 'user', content: contentText(value) }];
}

function messagesFromCompletion(value: unknown): RenderedLogMessage[] {
	if (!value) return [];
	if (Array.isArray(value))
		return value.flatMap(messageFromUnknown).map(message => ({
			...message,
			role: message.role === 'user' ? 'assistant' : message.role
		}));
	if (typeof value === 'object') {
		const record = value as Record<string, unknown>;
		if (Array.isArray(record.choices)) {
			return record.choices
				.flatMap(choice => {
					const choiceRecord =
						choice && typeof choice === 'object' ? (choice as Record<string, unknown>) : {};
					return messageFromUnknown(
						choiceRecord.message ?? choiceRecord.delta ?? choiceRecord.text
					);
				})
				.map(message => ({
					...message,
					role: message.role === 'user' ? 'assistant' : message.role
				}));
		}
		if (record.message !== undefined)
			return messageFromUnknown(record.message).map(message => ({
				...message,
				role: 'assistant'
			}));
		if (
			record.content !== undefined ||
			record.text !== undefined ||
			record.tool_calls !== undefined
		) {
			return messageFromUnknown({ role: 'assistant', ...record });
		}
	}
	return [{ role: 'assistant', content: contentText(value) }];
}

function messageFromUnknown(value: unknown): RenderedLogMessage[] {
	if (value === undefined || value === null) return [];
	if (typeof value !== 'object' || Array.isArray(value))
		return [{ role: 'user', content: contentText(value) }];
	const record = value as Record<string, unknown>;
	if (Array.isArray(record.parts)) return [messageFromNormalizedParts(record)];
	const role = normalizeRole(record.role);
	const content = contentText(record.content ?? record.text ?? record.message ?? '');
	const toolCalls = toolCallsFromUnknown(record.tool_calls ?? record.toolCalls);
	const name = typeof record.name === 'string' ? record.name : undefined;
	return [{ role, content, name, toolCalls }];
}

function messageFromNormalizedParts(record: Record<string, unknown>): RenderedLogMessage {
	const text: string[] = [];
	const parts: RenderedLogMessagePart[] = [];
	const toolCalls: NonNullable<RenderedLogMessage['toolCalls']> = [];
	const toolResults: NonNullable<RenderedLogMessage['toolResults']> = [];
	const reasoning: unknown[] = [];
	for (const part of record.parts as unknown[]) {
		if (!part || typeof part !== 'object') continue;
		const value = part as Record<string, unknown>;
		switch (value.type) {
			case 'text':
				if (typeof value.text === 'string') {
					text.push(value.text);
					parts.push({ type: 'text', text: value.text });
				}
				break;
			case 'toolCall':
				toolCalls.push({
					id: typeof value.id === 'string' ? value.id : undefined,
					name: typeof value.name === 'string' ? value.name : 'unknown',
					arguments: value.arguments
				});
				parts.push({ type: 'toolCall', ...toolCalls[toolCalls.length - 1] });
				break;
			case 'toolResult':
				toolResults.push({
					id: typeof value.id === 'string' ? value.id : undefined,
					name: typeof value.name === 'string' ? value.name : undefined,
					content: value.content,
					isError: typeof value.isError === 'boolean' ? value.isError : undefined
				});
				parts.push({ type: 'toolResult', ...toolResults[toolResults.length - 1] });
				break;
			case 'reasoning':
				reasoning.push(value.content);
				parts.push({ type: 'reasoning', content: value.content });
				break;
		}
	}
	return {
		role: normalizeRole(record.role),
		content: text.join('\n'),
		parts,
		toolCalls: toolCalls.length ? toolCalls : undefined,
		toolResults: toolResults.length ? toolResults : undefined,
		reasoning: reasoning.length ? reasoning : undefined
	};
}

function normalizeRole(value: unknown): RenderedLogMessage['role'] {
	if (value === 'system' || value === 'assistant' || value === 'tool') return value;
	if (value === 'developer') return 'system';
	return 'user';
}

function toolCallsFromUnknown(value: unknown): RenderedLogMessage['toolCalls'] {
	if (!Array.isArray(value)) return undefined;
	const calls = value.flatMap(item => {
		if (!item || typeof item !== 'object') return [];
		const record = item as Record<string, unknown>;
		const fn =
			record.function && typeof record.function === 'object'
				? (record.function as Record<string, unknown>)
				: record;
		const name = typeof fn.name === 'string' ? fn.name : 'unknown';
		const id = typeof record.id === 'string' ? record.id : undefined;
		return [{ id, name, arguments: parseMaybeJson(fn.arguments) }];
	});
	return calls.length ? calls : undefined;
}

function contentText(value: unknown): string {
	if (value === undefined || value === null) return '';
	if (typeof value === 'string') return value;
	if (typeof value === 'number' || typeof value === 'boolean') return String(value);
	if (Array.isArray(value)) {
		return value
			.map(item => {
				if (typeof item === 'string') return item;
				if (item && typeof item === 'object') {
					const record = item as Record<string, unknown>;
					if (typeof record.text === 'string') return record.text;
					if (typeof record.content === 'string') return record.content;
				}
				return summarizeLogValue(item);
			})
			.join('\n');
	}
	return summarizeLogValue(value);
}

function summarizeLogValue(value: unknown) {
	if (value === undefined || value === null || value === '') return '';
	if (typeof value === 'string') return value;
	try {
		return JSON.stringify(value, null, 2);
	} catch {
		return String(value);
	}
}

function downloadJson(value: unknown) {
	const blob = new Blob([JSON.stringify(value, null, 2)], {
		type: 'application/json'
	});
	const url = URL.createObjectURL(blob);
	const anchor = document.createElement('a');
	anchor.href = url;
	anchor.download = 'agentgateway-log.json';
	anchor.click();
	URL.revokeObjectURL(url);
}

function CostSummary(props: { entry: LogEntry }) {
	if (props.entry.cost == null) return <span className="log-cost-summary empty">—</span>;
	return <span className="log-cost-summary">{formatCost(props.entry.cost)}</span>;
}

function attributeNumber(value: unknown, keys: string[]) {
	if (!value || typeof value !== 'object') return undefined;
	const record = value as Record<string, unknown>;
	for (const key of keys) {
		const direct = record[key];
		if (typeof direct === 'number') return direct;
		if (typeof direct === 'string' && Number.isFinite(Number(direct))) return Number(direct);
	}
	return undefined;
}

function TokenBar(props: {
	input: number;
	output: number;
	cacheRead?: number;
	cacheWrite?: number;
	inputAudio?: number;
	reasoning?: number;
	outputAudio?: number;
	splitOutput: boolean;
}) {
	const {
		input,
		cacheRead,
		cacheWrite,
		uncached,
		audio: inputAudio
	} = splitInputTokens(props.input, props.cacheRead, props.cacheWrite, props.inputAudio);
	const {
		output,
		generated,
		reasoning,
		audio: outputAudio
	} = splitOutputTokens(props.output, props.reasoning, props.outputAudio);
	const total = input + output;
	if (!total) return null;
	const inputPct = (uncached / total) * 100;
	const cacheReadPct = (cacheRead / total) * 100;
	const cacheWritePct = (cacheWrite / total) * 100;
	const inputAudioPct = (inputAudio / total) * 100;
	const outputPct = (output / total) * 100;
	const generatedPct = (generated / total) * 100;
	const reasoningPct = (reasoning / total) * 100;
	const outputAudioPct = (outputAudio / total) * 100;
	const title = [
		tr('llmOps.logs.usageBarItem', {
			label: tr('llmOps.logs.usageBarInput'),
			amount: formatNumber(input)
		}),
		tr('llmOps.logs.usageBarItem', {
			label: tr('llmOps.logs.usageBarUncached'),
			amount: formatNumber(uncached)
		}),
		cacheRead
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarCacheRead'),
					amount: formatNumber(cacheRead)
				})
			: null,
		cacheWrite
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarCacheWrite'),
					amount: formatNumber(cacheWrite)
				})
			: null,
		inputAudio
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarInputAudio'),
					amount: formatNumber(inputAudio)
				})
			: null,
		props.splitOutput
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarGenerated'),
					amount: formatNumber(generated)
				})
			: null,
		props.splitOutput && reasoning
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarReasoning'),
					amount: formatNumber(reasoning)
				})
			: null,
		props.splitOutput && outputAudio
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarOutputAudio'),
					amount: formatNumber(outputAudio)
				})
			: null,
		!props.splitOutput
			? tr('llmOps.logs.usageBarItem', {
					label: tr('llmOps.logs.usageBarOutput'),
					amount: formatNumber(output)
				})
			: null
	]
		.filter(Boolean)
		.join(' / ');
	return (
		<UsageBar
			title={title}
			segments={[
				{ key: 'input', value: inputPct, className: 'token-bar-input' },
				{
					key: 'cache-read',
					value: cacheReadPct,
					className: 'token-bar-cache-read'
				},
				{
					key: 'cache-write',
					value: cacheWritePct,
					className: 'token-bar-cache-write'
				},
				{
					key: 'input-audio',
					value: inputAudioPct,
					className: 'token-bar-audio'
				},
				{
					key: 'combined-output',
					value: props.splitOutput ? 0 : outputPct,
					className: 'token-bar-output'
				},
				{
					key: 'generated',
					value: props.splitOutput ? generatedPct : 0,
					className: 'token-bar-output'
				},
				{
					key: 'reasoning',
					value: props.splitOutput ? reasoningPct : 0,
					className: 'token-bar-reasoning'
				},
				{
					key: 'output-audio',
					value: props.splitOutput ? outputAudioPct : 0,
					className: 'token-bar-audio'
				}
			]}
		/>
	);
}

function CostBar(props: { usage: LogUsageDetail }) {
	const usage = props.usage;
	const components = [
		['input', tr('llmOps.logs.usageBarInput'), usage.inputCost, 'token-bar-input'],
		[
			'cache read',
			tr('llmOps.logs.usageBarCacheRead'),
			usage.cacheReadCost,
			'token-bar-cache-read'
		],
		[
			'cache write',
			tr('llmOps.logs.usageBarCacheWrite'),
			usage.cacheWriteCost,
			'token-bar-cache-write'
		],
		['input audio', tr('llmOps.logs.usageBarInputAudio'), usage.inputAudioCost, 'token-bar-audio'],
		['generated', tr('llmOps.logs.usageBarGenerated'), usage.outputCost, 'token-bar-output'],
		['reasoning', tr('llmOps.logs.usageBarReasoning'), usage.reasoningCost, 'token-bar-reasoning'],
		[
			'output audio',
			tr('llmOps.logs.usageBarOutputAudio'),
			usage.outputAudioCost,
			'token-bar-audio'
		]
	] as const;
	const total = components.reduce((sum, [, , cost]) => sum + Math.max(cost ?? 0, 0), 0);
	if (!total) return null;
	const title = components
		.flatMap(([, label, cost]) =>
			cost != null && cost > 0
				? [tr('llmOps.logs.usageBarItem', { label, amount: formatCost(cost) })]
				: []
		)
		.join(' / ');
	return (
		<UsageBar
			title={title}
			segments={components.map(([key, , cost, className]) => ({
				key,
				value: (Math.max(cost ?? 0, 0) / total) * 100,
				className
			}))}
		/>
	);
}

function UsageBar(props: {
	title: string;
	segments: Array<{ key: string; value: number; className: string }>;
}) {
	return (
		<div className="token-bar" title={props.title}>
			{props.segments
				.filter(segment => segment.value > 0)
				.map(segment => (
					<div
						className={segment.className}
						key={segment.key}
						style={{ width: `${segment.value}%` }}
					/>
				))}
		</div>
	);
}

function splitInputTokens(
	inputTokens: number,
	cacheReadTokens?: number,
	cacheWriteTokens?: number,
	inputAudioTokens?: number
) {
	const input = Math.max(inputTokens, 0);
	const audio = Math.min(Math.max(inputAudioTokens ?? 0, 0), input);
	const cacheRead = Math.min(Math.max(cacheReadTokens ?? 0, 0), input - audio);
	const cacheWrite = Math.min(Math.max(cacheWriteTokens ?? 0, 0), input - audio - cacheRead);
	return {
		input,
		uncached: input - audio - cacheRead - cacheWrite,
		cacheRead,
		cacheWrite,
		audio
	};
}

function splitOutputTokens(
	outputTokens: number,
	reasoningTokens?: number,
	outputAudioTokens?: number
) {
	const output = Math.max(outputTokens, 0);
	const reasoning = Math.min(Math.max(reasoningTokens ?? 0, 0), output);
	const audio = Math.min(Math.max(outputAudioTokens ?? 0, 0), output - reasoning);
	return {
		output,
		generated: output - reasoning - audio,
		reasoning,
		audio
	};
}

function slotToken(name: string) {
	return `\uE000${name}\uE001`;
}

function renderSlots(text: string, slots: Record<string, ReactNode>): ReactNode {
	const parts = text.split(/(\uE000[^\uE001]+\uE001)/);
	const keys = contentKeys(parts);
	return parts.map((part, index) => {
		if (part.startsWith('\uE000') && part.endsWith('\uE001')) {
			const name = part.slice(1, -1);
			return <Fragment key={keys[index]}>{slots[name]}</Fragment>;
		}
		return part ? <Fragment key={keys[index]}>{part}</Fragment> : null;
	});
}
