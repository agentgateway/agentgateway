import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button, Checkbox, Input, Tag } from 'antd';
import { ChevronDown, Database, Pencil, Plus, RefreshCw, Search, Trash2 } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import {
	type CatalogModel,
	type CatalogRates,
	getModelCatalog,
	type ModelCatalog
} from '@/api/costsApi';
import { catalogProviderKeys } from '@/components/CatalogModelSelector';
import { ConfigDiffSaveActions, ConfigSaveButton } from '@/components/ConfigDiffDrawer';
import { DataTable } from '@/components/DataTable';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import {
	ConfirmDialog,
	Drawer,
	Dropdown,
	Field,
	formatNumber,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { providerDisplayName, providerReferenceName } from '@/config';
import { contentKeys } from '@/contentKeys';
import { configuredCostSources, refreshBaseCostsAndConfigure } from '@/costs';
import {
	takeHybridFileWriteOverride,
	useConfigResourcesByKind,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
import { deepEqual } from '@/mergeEdits';
import { catalogProviderName, wildcardMatchesModel } from '@/modelResolution';
import { outgoingModelSettings } from '@/outgoingModel';
import type { LlmModel, LlmProvider } from '@/types';

const fields = [
	['input', 'Input'],
	['output', 'Output'],
	['cacheRead', 'Cache read'],
	['cacheWrite', 'Cache write']
] as const;
const extraFields = [
	['reasoning', 'Reasoning'],
	['inputAudio', 'Audio input'],
	['outputAudio', 'Audio output'],
	['perPage', 'Per page'],
	['perAudioMinute', 'Per audio minute']
] as const;
type Tier = NonNullable<CatalogModel['tiers']>[number];
type Price = { provider: string; model: string; entry: CatalogModel; custom?: CatalogModel };
const dollars = new Intl.NumberFormat('en-US', {
	style: 'currency',
	currency: 'USD',
	maximumFractionDigits: 10
});
function price(value?: string) {
	return value == null ? '—' : dollars.format(Number(value));
}

function providerId(provider: string) {
	switch (provider) {
		case 'aws.bedrock':
			return 'bedrock';
		case 'gcp.vertex_ai':
			return 'vertex';
		case 'gcp.gemini':
			return 'gemini';
		default:
			return provider;
	}
}

function providerName(provider: string) {
	return provider === 'gcp.vertex_ai' ? 'Vertex AI' : providerDisplayName(providerId(provider));
}

function catalogRows(data: ModelCatalog | null | undefined, custom: ModelCatalog) {
	const rows: Price[] = [];
	for (const provider of new Set([
		...Object.keys(data?.providers ?? {}),
		...Object.keys(custom.providers)
	])) {
		const models = data?.providers[provider]?.models ?? {};
		const overrides = custom.providers[provider]?.models ?? {};
		for (const model of new Set([...Object.keys(models), ...Object.keys(overrides)])) {
			const override = overrides[model];
			const entry = models[model] ?? overrides[model];
			rows.push({
				provider,
				model,
				entry,
				custom:
					Object.keys(override?.rates ?? {}).length || override?.tiers?.length
						? override
						: undefined
			});
		}
	}
	return rows.sort(
		(a, b) =>
			Number(!!b.custom) - Number(!!a.custom) ||
			(b.entry.released ?? '').localeCompare(a.entry.released ?? '') ||
			providerName(a.provider).localeCompare(providerName(b.provider)) ||
			a.model.localeCompare(b.model)
	);
}

function reachablePrices(rows: Price[], models: LlmModel[], providers: LlmProvider[]) {
	const routes = models.flatMap(model => {
		const reference = providerReferenceName(model.provider);
		if (reference && !providers.some(p => p.name === reference)) return [];
		const keys = catalogProviderKeys(catalogProviderName(model.provider, providers));
		const { fixed, expression } = outgoingModelSettings(model, providers);
		let pattern = fixed || model.name;
		if (expression && expression !== 'llmRequest.model') {
			// Only narrow the catalog when the rewrite is statically understood.
			const strip = /^llmRequest\.model\.strip(Prefix|Suffix)\((["'])([^"'\\]+)\2\)$/.exec(
				expression
			);
			if (!strip) pattern = '*';
			else if (strip[1] === 'Prefix' && pattern.startsWith(strip[3]))
				pattern = pattern.slice(strip[3].length);
			else if (strip[1] === 'Suffix' && pattern.endsWith(strip[3]))
				pattern = pattern.slice(0, -strip[3].length);
			else if (pattern.includes('*')) pattern = '*';
		}
		return [{ keys, pattern }];
	});
	return rows.filter(row =>
		routes.some(({ keys, pattern }) => {
			if (!keys.includes(row.provider.toLowerCase())) return false;
			if (wildcardMatchesModel(pattern, row.model)) return true;
			const vertex = row.provider === 'gcp.vertex_ai';
			const canonical = vertex
				? pattern.replace(
						/^(?:.*publishers\/(?:google|anthropic)\/models\/|google\/|anthropic\/|models\/)/,
						''
					)
				: row.provider === 'azure'
					? pattern.toLowerCase()
					: pattern;
			const base = canonical.replace(/-\d{4}-?\d{2}-?\d{2}$/, '');
			return (
				wildcardMatchesModel(canonical, row.model) ||
				wildcardMatchesModel(base, row.model) ||
				(vertex && row.model.startsWith(`${base.split('@')[0]}@`))
			);
		})
	);
}

export function CostsPage() {
	const client = useQueryClient();
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const rawConfig = useRawGatewayConfig();
	const stored = useConfigResourcesByKind('modelCatalog', { enabled: hybrid });
	const database = stored.data?.resources.find(item => item.source === 'database');
	const active = useQuery({ queryKey: ['model-catalog'], queryFn: getModelCatalog, retry: false });
	const files = useMemo(() => configuredCostSources(rawConfig.data), [rawConfig.data]);
	const sourceKeys = contentKeys(files.map(source => source.file ?? 'inline'));
	const baseFile = files.find(source => source.file)?.file;
	const inline = files.filter(source => 'inline' in source);
	const overlay = hybrid ? database?.value.custom : inline[0]?.inline;
	const custom = useMemo(
		() =>
			typeof overlay === 'object' && overlay && 'providers' in overlay
				? (overlay as ModelCatalog)
				: { providers: {} },
		[overlay]
	);
	const loading = runtime.isLoading || rawConfig.isLoading || stored.isLoading;
	const configError = runtime.error ?? rawConfig.error ?? stored.error;
	const readOnly = configError
		? configError.message
		: stored.forbidden
			? 'Your access does not include the database catalog.'
			: !hybrid &&
					(inline.length > 1 ||
						typeof overlay === 'string' ||
						custom.metadata ||
						(inline.length && files.at(-1) !== inline[0]))
				? 'Edit the catalog in the configuration file to preserve its source order and metadata.'
				: null;
	const update = useUpdateConfig();
	const upsert = useUpsertConfigResource();
	const [refreshing, setRefreshing] = useState(false);
	const [message, setMessage] = useState('');
	const [refreshError, setRefreshError] = useState('');
	const [sourcesOpen, setSourcesOpen] = useState(false);
	const [hash, setHash] = useState(window.location.hash);
	useEffect(() => {
		const sync = () => setHash(window.location.hash);
		window.addEventListener('hashchange', sync);
		window.addEventListener('popstate', sync);
		return () => {
			window.removeEventListener('hashchange', sync);
			window.removeEventListener('popstate', sync);
		};
	}, []);
	const [search, setSearch] = useState('');
	const [provider, setProvider] = useState('');
	const [onlyReachable, setOnlyReachable] = useState(true);
	const models = useConfigResourcesByKind('llm.model', { enabled: onlyReachable });
	const shared = useConfigResourcesByKind('llm.provider', { enabled: onlyReachable });
	const [onlyCustom, setOnlyCustom] = useState(false);
	const [page, setPage] = useState(1);
	const rows = useMemo(() => catalogRows(active.data, custom), [active.data, custom]);
	const filteredRows = useMemo(() => {
		if (!onlyReachable || models.isError || shared.isError || !models.data || !shared.data)
			return rows;
		return reachablePrices(
			rows,
			models.data.resources.map(r => r.value),
			shared.data.resources.map(r => r.value)
		);
	}, [rows, onlyReachable, models.data, shared.data, models.isError, shared.isError]);
	const providers = useMemo(
		() =>
			[...new Set(rows.map(r => r.provider))].sort((a, b) =>
				providerName(a).localeCompare(providerName(b))
			),
		[rows]
	);
	const terms = search.trim().toLowerCase().split(/\s+/);
	const visibleProviders = useMemo(
		() => new Set(filteredRows.map(r => r.provider)),
		[filteredRows]
	);
	const selectedProvider = visibleProviders.has(provider) ? provider : '';
	const matches = filteredRows.filter(
		row =>
			(!selectedProvider || row.provider === selectedProvider) &&
			(!onlyCustom || row.custom) &&
			terms.every(term =>
				[row.provider, providerName(row.provider), row.model, row.entry.name].some(text =>
					text?.toLowerCase().includes(term)
				)
			)
	);
	const count = filteredRows.filter(row => row.custom).length;
	function reload() {
		void client.invalidateQueries({ queryKey: ['model-catalog'] });
		void client.invalidateQueries({ queryKey: ['cost-models'] });
	}
	async function refresh() {
		if (hybrid && baseFile) takeHybridFileWriteOverride();
		setRefreshing(true);
		setMessage('');
		setRefreshError('');
		try {
			const result = await refreshBaseCostsAndConfigure(update);
			if (hybrid) await stored.refetch();
			reload();
			setMessage(
				`Refreshed ${formatNumber(result.models)} models from ${formatNumber(result.providers)} providers.`
			);
		} catch (err) {
			setRefreshError(err instanceof Error ? err.message : 'Could not refresh the catalog.');
		} finally {
			setRefreshing(false);
		}
	}
	const params = new URLSearchParams(hash.slice(1));
	const selected = rows.find(
		row => row.provider === params.get('provider') && row.model === params.get('model')
	);
	function open(row?: Price) {
		upsert.reset();
		const next = row
			? `#${new URLSearchParams({ provider: row.provider, model: row.model })}`
			: '#add';
		window.history.pushState(
			window.history.state,
			'',
			window.location.pathname + window.location.search + next
		);
		setHash(next);
	}
	function close() {
		window.history.replaceState(
			window.history.state,
			'',
			window.location.pathname + window.location.search
		);
		setHash('');
		upsert.reset();
	}
	return (
		<div className="page-stack">
			<PageHeader
				title="LLM Costs"
				description="Prices in USD per 1M tokens. Select a model to see pricing tiers or override its rates."
				actions={
					<div className="button-row">
						<Button icon={<Database size={16} />} onClick={() => setSourcesOpen(true)}>
							Catalog sources
						</Button>
						<Button
							type="primary"
							icon={<Plus size={16} />}
							disabled={loading || !!readOnly}
							onClick={() => open()}
						>
							Add custom cost
						</Button>
					</div>
				}
			/>
			{readOnly && (
				<StatusBanner state="warn" title="Custom costs are read-only">
					{readOnly}
				</StatusBanner>
			)}
			{active.error && (
				<StatusBanner state="bad" title="Could not load model pricing">
					{active.error.message}{' '}
					<Button size="small" onClick={() => void active.refetch()}>
						Retry
					</Button>
				</StatusBanner>
			)}
			<Panel className="cost-catalog">
				<div className="cost-toolbar">
					<Input
						aria-label="Search models"
						placeholder="Search models or providers"
						prefix={<Search size={16} />}
						allowClear
						value={search}
						onChange={e => {
							setSearch(e.target.value);
							setPage(1);
						}}
					/>
					<Dropdown
						ariaLabel="Provider"
						searchable
						value={selectedProvider}
						options={[
							{ value: '', label: 'All providers' },
							...providers
								.filter(id => visibleProviders.has(id))
								.map(id => ({
									value: id,
									label: providerName(id),
									icon: <ProviderIcon provider={providerId(id)} />,
									searchText: id
								}))
						]}
						onChange={id => {
							setProvider(id);
							setPage(1);
						}}
					/>
					<Tooltip content="Show models that configured routes can reach. Dynamic rewrites may include every model from a provider.">
						<Checkbox
							checked={onlyReachable}
							onChange={e => {
								setOnlyReachable(e.target.checked);
								setProvider(selectedProvider);
								setPage(1);
							}}
						>
							Reachable only
						</Checkbox>
					</Tooltip>
					{(count > 0 || onlyCustom) && (
						<Checkbox
							checked={onlyCustom}
							onChange={e => {
								setOnlyCustom(e.target.checked);
								setPage(1);
							}}
						>
							Custom only ({count})
						</Checkbox>
					)}
					{!active.isLoading && (
						<span className="cost-count">
							{formatNumber(matches.length)} {matches.length === 1 ? 'model' : 'models'}
						</span>
					)}
				</div>
				{onlyReachable && (models.isError || shared.isError) && (
					<StatusBanner state="warn" title="Reachability filter unavailable">
						Could not load model and provider configuration. Showing the full catalog.
					</StatusBanner>
				)}
				<DataTable<Price>
					size="middle"
					loading={active.isLoading || (onlyReachable && (models.isLoading || shared.isLoading))}
					rowKey={row => JSON.stringify([row.provider, row.model])}
					dataSource={matches}
					scroll={{ x: 920 }}
					pagination={{
						current: page,
						pageSize: 20,
						showSizeChanger: false,
						hideOnSinglePage: true,
						onChange: setPage
					}}
					locale={{
						emptyText: rows.length ? 'No models match these filters.' : 'No model prices available.'
					}}
					columns={[
						{
							title: 'Provider',
							key: 'provider',
							width: 178,
							sorter: (a, b) => providerName(a.provider).localeCompare(providerName(b.provider)),
							render: (_, r) => (
								<span className="cost-provider">
									<ProviderIcon provider={providerId(r.provider)} />
									{providerName(r.provider)}
								</span>
							)
						},
						{
							title: 'Model',
							key: 'model',
							className: 'wide',
							sorter: (a, b) => a.model.localeCompare(b.model),
							render: (_, r) => (
								<div className="cost-model">
									<button type="button" onClick={() => open(r)}>
										{r.model}
									</button>
									{r.custom && <Tag color="purple">Custom</Tag>}
									{!!r.entry.tiers?.length && (
										<small>
											{r.entry.tiers.length} {r.entry.tiers.length === 1 ? 'tier' : 'tiers'}
										</small>
									)}
								</div>
							)
						},
						...fields.map(([key, title]) => ({
							title,
							key,
							width: key.startsWith('cache') ? 130 : 108,
							align: 'right' as const,
							sorter: (a: Price, b: Price, order?: 'ascend' | 'descend' | null) => {
								const left = a.entry.rates?.[key],
									right = b.entry.rates?.[key];
								if (left == null || right == null)
									return (
										(Number(left == null) - Number(right == null)) * (order === 'descend' ? -1 : 1)
									);
								return Number(left) - Number(right);
							},
							render: (_: unknown, row: Price) => (
								<span className={row.entry.rates?.[key] == null ? 'cost-missing' : undefined}>
									{price(row.entry.rates?.[key])}
								</span>
							)
						})),
						{
							key: 'edit',
							width: 52,
							render: (_, row) => (
								<div className="row-actions">
									<Tooltip content="Model pricing">
										<Button
											type="text"
											size="small"
											aria-label={`Pricing for ${row.provider}/${row.model}`}
											icon={<Pencil size={15} />}
											onClick={() => open(row)}
										/>
									</Tooltip>
								</div>
							)
						}
					]}
				/>
			</Panel>
			{sourcesOpen && (
				<Drawer
					title="Catalog sources"
					onClose={() => setSourcesOpen(false)}
					saving={refreshing}
					footer={
						<ConfigSaveButton
							disabled={
								loading || refreshing || upsert.isPending || !!configError || stored.forbidden
							}
							allowHybridWrite={!baseFile}
							hybridFileWriteMessage={`Base costs are stored in ${baseFile}. File writes are disabled in hybrid mode.`}
							onClick={() => void refresh()}
						>
							<RefreshCw size={16} className={refreshing ? 'spin' : undefined} />
							Refresh base costs
						</ConfigSaveButton>
					}
				>
					<div className="policy-editor-stack">
						<p className="muted-copy">
							The gateway uses the newest dated catalog, then applies custom rates. File overrides
							take precedence over database overrides.
						</p>
						{active.data?.metadata?.generatedAt && (
							<strong>
								Active catalog · {new Date(active.data.metadata.generatedAt).toLocaleDateString()}
							</strong>
						)}
						<ul className="cost-sources">
							<li>Built-in catalog</li>
							{database?.value.base != null && <li>Database · Base catalog</li>}
							{database?.value.custom != null && <li>Database · Custom rates</li>}
							{files.map((source, index) => (
								<li key={sourceKeys[index]}>File · {source.file ?? 'Inline catalog'}</li>
							))}
						</ul>
						{message && <StatusBanner state="ok" title={message} />}
						{refreshError && (
							<StatusBanner state="bad" title="Refresh failed">
								{refreshError}
							</StatusBanner>
						)}
					</div>
				</Drawer>
			)}
			{!loading && !active.isLoading && (selected || hash === '#add') && (
				<PriceEditor
					key={hash}
					row={selected}
					custom={custom}
					providers={providers}
					rows={rows}
					provider={selectedProvider}
					readOnly={!!readOnly || loading}
					saving={upsert.isPending}
					error={upsert.error?.message}
					onClose={close}
					onSave={async next => {
						await upsert.mutateAsync({
							kind: 'modelCatalog',
							previousId: database?.id,
							row: database,
							value: { ...database?.value, custom: next }
						});
						reload();
						close();
					}}
				/>
			)}
		</div>
	);
}

function updateRates(
	original: ModelCatalog,
	provider: string,
	model: string,
	rates: CatalogRates,
	tiers: Tier[]
) {
	const next = structuredClone(original);
	const providers = new Map(Object.entries(next.providers));
	const source = providers.get(provider) ?? { models: {} };
	const models = new Map(Object.entries(source.models));
	const entry = models.get(model) ?? {};
	if (Object.keys(rates).length) entry.rates = rates;
	else delete entry.rates;
	if (tiers.length) entry.tiers = tiers;
	else delete entry.tiers;
	if (Object.keys(entry).length) models.set(model, entry);
	else models.delete(model);
	if (models.size) providers.set(provider, { ...source, models: Object.fromEntries(models) });
	else providers.delete(provider);
	return { ...next, providers: Object.fromEntries(providers) };
}

function PriceEditor(props: {
	row?: Price;
	providers: string[];
	rows: Price[];
	provider: string;
	readOnly: boolean;
	saving: boolean;
	error?: string;
	onClose: () => void;
	custom: ModelCatalog;
	onSave: (next: ModelCatalog) => Promise<void>;
}) {
	const [original] = useState(props.custom);
	const [row] = useState(props.row);
	const [provider, setProvider] = useState(row?.provider ?? props.provider);
	const [model, setModel] = useState(row?.model ?? '');
	const [draft, setDraft] = useState<CatalogRates>(row?.custom?.rates ?? {});
	const [customizing, setCustomizing] = useState(!row || Object.keys(draft).length > 0);
	const [tiers, setTiers] = useState<Tier[]>(row?.custom?.tiers ?? []);
	const [error, setError] = useState('');
	const [removing, setRemoving] = useState(false);
	const choices = props.rows.filter(item => item.provider === provider.trim());
	const selected = row ?? choices.find(item => item.model === model.trim());
	const dirty =
		!deepEqual(draft, row?.custom?.rates ?? {}) ||
		!deepEqual(tiers, row?.custom?.tiers ?? []) ||
		(!row && (!!model || provider !== props.provider));
	const duplicate = !row && selected?.custom;
	const services = [
		...new Set([...(row?.entry.tiers ?? []), ...tiers].map(tier => tier.serviceTier))
	];
	function validate(remove = false) {
		let problem = '';
		if (!deepEqual(original, props.custom))
			problem = 'Custom costs have changed. Reopen the editor to load them.';
		else if (!provider.trim() || !model.trim()) problem = 'Enter a provider and model.';
		else if (duplicate) problem = 'This model already has custom rates. Edit it in the catalog.';
		else if (!remove) {
			if (!Object.keys(draft).length && !tiers.length && !row?.custom)
				problem = 'Enter at least one custom rate.';
			if (tiers.some(tier => !Object.keys(tier.rates).length))
				problem = 'Enter a rate for each threshold or use catalog rates for the tier.';
			for (const rates of [draft, ...tiers.map(t => t.rates)]) {
				const values = Object.values(rates).flatMap(value =>
					typeof value === 'object' ? Object.values(value) : [value]
				);
				if (values.some(value => !/^\d+(\.\d{1,6})?$/.test(String(value))))
					problem = 'Use non-negative rates with up to six decimal places.';
			}
		}
		setError(problem);
		return !problem;
	}
	function preview(remove = false) {
		return updateRates(
			original,
			provider.trim(),
			model.trim(),
			remove ? {} : draft,
			remove ? [] : tiers
		);
	}
	async function save(remove = false) {
		setRemoving(false);
		if (!validate(remove)) return;
		try {
			await props.onSave(preview(remove));
		} catch (err) {
			setError(err instanceof Error ? err.message : 'Could not save rates.');
		}
	}
	return (
		<Drawer
			title={props.row ? 'Model pricing' : 'Add custom cost'}
			onClose={props.onClose}
			dirty={dirty}
			saving={props.saving}
			error={error || props.error}
			headerActions={
				props.row?.custom &&
				!props.readOnly && (
					<Tooltip content="Remove custom rates">
						<Button
							danger
							disabled={props.saving}
							aria-label="Remove custom rates"
							icon={<Trash2 size={15} />}
							onClick={() => setRemoving(true)}
						/>
					</Tooltip>
				)
			}
			footer={close =>
				props.readOnly ? (
					<Button onClick={close}>Close</Button>
				) : (
					<ConfigDiffSaveActions
						resourceDiff={() => ({ original, modified: preview() })}
						diffTitle="Custom rates diff"
						saveLabel="Save custom rates"
						saving={props.saving}
						saveDisabled={!dirty}
						beforeDiff={() => validate()}
						onCancel={close}
						onSave={() => void save()}
					/>
				)
			}
		>
			<div className="policy-editor-stack">
				{props.row ? (
					<div className="cost-identity">
						<ProviderIcon provider={providerId(provider)} />
						<div>
							<small>{providerName(provider)}</small>
							<h3>{model}</h3>
						</div>
					</div>
				) : (
					<div className="form-grid">
						<Field label="Provider">
							{id => (
								<FreeformCombobox
									id={id}
									ariaLabel="Provider"
									placeholder="openai"
									value={provider}
									options={props.providers}
									onChange={setProvider}
								/>
							)}
						</Field>
						<Field label="Model">
							{id => (
								<FreeformCombobox
									id={id}
									ariaLabel="Model"
									placeholder="gpt-5-mini"
									value={model}
									options={choices.map(row => row.model)}
									onChange={setModel}
								/>
							)}
						</Field>
					</div>
				)}
				{duplicate && (
					<StatusBanner state="warn" title="This model already has custom rates">
						Edit its prices from the catalog.
					</StatusBanner>
				)}
				<div>
					<div className="cost-tier-header">
						<h3>Token pricing</h3>
						{!props.readOnly && !customizing && (
							<Button type="link" size="small" onClick={() => setCustomizing(true)}>
								Customize
							</Button>
						)}
					</div>
					<p className="muted-copy">
						USD per 1M tokens.
						{customizing &&
							!props.readOnly &&
							' Leave a custom rate blank to use the catalog price.'}
					</p>
					<RateTable
						active={selected?.entry.rates}
						draft={draft}
						onChange={
							props.readOnly || !customizing
								? undefined
								: next => {
										setError('');
										setDraft(next);
									}
						}
					/>
				</div>
				{services.length > 0 && (
					<div className="cost-tiers">
						{services.map(service => {
							const active = (row?.entry.tiers ?? []).filter(t => t.serviceTier === service);
							const overrides = tiers.filter(t => t.serviceTier === service);
							const editing = overrides.length > 0;
							return (editing ? overrides : active).map(tier => (
								<details
									className="cost-tier"
									key={JSON.stringify([service, tier.contextOver ?? 0])}
								>
									<summary>
										<span>{service || 'Context pricing'}</span>
										{tier.contextOver ? (
											<small>Over {formatNumber(tier.contextOver)} tokens</small>
										) : null}
										{editing && <Tag>Custom</Tag>}
										<ChevronDown size={16} />
									</summary>
									{!props.readOnly && (
										<div className="cost-tier-header">
											<p className="muted-copy">
												{active.length > 1
													? 'Changes apply to all thresholds in this tier.'
													: 'USD per 1M tokens.'}
											</p>
											<Button
												size="small"
												type="link"
												onClick={() => {
													setError('');
													setTiers(
														editing
															? tiers.filter(item => item.serviceTier !== service)
															: [...tiers, ...active]
													);
												}}
											>
												{editing ? 'Use catalog rates' : 'Customize'}
											</Button>
										</div>
									)}
									<RateTable
										tier
										active={active.find(item => item.contextOver === tier.contextOver)?.rates}
										draft={tier.rates}
										onChange={
											!editing || props.readOnly
												? undefined
												: rates => {
														setError('');
														setTiers(
															tiers.map(item => (item === tier ? { ...item, rates } : item))
														);
													}
										}
									/>
								</details>
							));
						})}
					</div>
				)}
			</div>
			{removing && (
				<ConfirmDialog
					destructive
					title="Remove custom rates?"
					confirmLabel="Remove rates"
					onCancel={() => setRemoving(false)}
					onConfirm={() => void save(true)}
				>
					Remove all custom rates and tier overrides for {model}?
				</ConfirmDialog>
			)}
		</Drawer>
	);
}

function RateTable(props: {
	active?: CatalogRates;
	draft: CatalogRates;
	tier?: boolean;
	onChange?: (rates: CatalogRates) => void;
}) {
	const { active, draft, onChange } = props;
	const ttls = new Set([
		...Object.keys(active?.cacheWriteDetails ?? {}),
		...Object.keys(draft.cacheWriteDetails ?? {})
	]);
	function rateRow(
		title: string,
		current: string | undefined,
		value: string | undefined,
		change: (next: string) => void
	) {
		return (
			<tr key={title}>
				<td>{title}</td>
				<td>{price(current)}</td>
				{onChange && (
					<td>
						<Input
							aria-label={title}
							prefix="$"
							placeholder="Default"
							inputMode="decimal"
							value={value ?? ''}
							onChange={e => change(e.target.value.trim())}
						/>
					</td>
				)}
			</tr>
		);
	}
	return (
		<table className="cost-rates">
			<thead>
				<tr>
					<th>Rate</th>
					<th>Active rate</th>
					{onChange && <th>Custom rate</th>}
				</tr>
			</thead>
			<tbody>
				{[...fields, ...extraFields].map(([key, title]) => {
					if (
						(props.tier || !fields.some(([name]) => key === name)) &&
						active?.[key] == null &&
						draft[key] == null
					)
						return null;
					return rateRow(title, active?.[key], draft[key], value => {
						const next = { ...draft };
						if (value) next[key] = value;
						else delete next[key];
						onChange?.(next);
					});
				})}
				{[...ttls].map(ttl =>
					rateRow(
						`Cache write (${ttl})`,
						active?.cacheWriteDetails?.[ttl],
						draft.cacheWriteDetails?.[ttl],
						value => {
							const next = { ...draft };
							const details = { ...draft.cacheWriteDetails };
							if (value) details[ttl] = value;
							else delete details[ttl];
							if (Object.keys(details).length) next.cacheWriteDetails = details;
							else delete next.cacheWriteDetails;
							onChange?.(next);
						}
					)
				)}
			</tbody>
		</table>
	);
}
