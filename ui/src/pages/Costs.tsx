import { Button, Input, Table, Tag } from 'antd';
import { Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { ConfigSaveButton } from '@/components/ConfigDiffDrawer';
import { EmptyState, formatNumber, PageHeader, Panel, StatusBanner } from '@/components/Primitives';
import {
	type CostCatalogSource,
	configuredCostSources,
	refreshBaseCostsAndConfigure
} from '@/costs';
import {
	takeHybridFileWriteOverride,
	useConfigResourcesByKind,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
import { tr } from '@/i18n';

type CustomCostRow = {
	provider: string;
	model: string;
	input: string;
	output: string;
	cacheRead: string;
	cacheWrite: string;
};

function getCustomCostColumns(): Array<{
	title: string;
	field: keyof CustomCostRow;
	placeholder: string;
	rate?: boolean;
}> {
	return [
		{ title: tr('llmOps.shared.provider'), field: 'provider', placeholder: 'openai' },
		{ title: tr('llmOps.shared.model'), field: 'model', placeholder: 'gpt-5-mini' },
		{ title: tr('llmOps.costs.columnInput'), field: 'input', placeholder: '0.25', rate: true },
		{ title: tr('llmOps.costs.columnOutput'), field: 'output', placeholder: '2.00', rate: true },
		{
			title: tr('llmOps.costs.columnCacheRead'),
			field: 'cacheRead',
			placeholder: '0.025',
			rate: true
		},
		{
			title: tr('llmOps.costs.columnCacheWrite'),
			field: 'cacheWrite',
			placeholder: '0.30',
			rate: true
		}
	];
}

type DisplayCostSource = CostCatalogSource & {
	storage: 'database' | 'file';
	labelKind: 'base' | 'custom' | 'inline' | 'unknown' | 'file';
	filePath?: string;
};

export function CostsPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const rawConfig = useRawGatewayConfig();
	const catalogQuery = useConfigResourcesByKind('modelCatalog', { enabled: hybrid });
	const configDataLoading = runtime.isLoading || rawConfig.isLoading || catalogQuery.isLoading;
	const configDataError = runtime.error ?? rawConfig.error ?? catalogQuery.error;
	const customCostsUnavailable =
		configDataLoading || Boolean(configDataError) || catalogQuery.forbidden;
	const updateConfig = useUpdateConfig();
	const upsertResource = useUpsertConfigResource();
	const [refreshing, setRefreshing] = useState(false);
	const [message, setMessage] = useState<string | null>(null);
	const [error, setError] = useState<string | null>(null);
	const catalog = useMemo(
		() =>
			catalogQuery.data?.resources.find(resource => resource.source === 'database')?.value ?? {},
		[catalogQuery.data]
	);
	const sources = useMemo(
		() => [
			...databaseCostSources(catalog),
			...configuredCostSources(rawConfig.data).map(fileCostSource)
		],
		[rawConfig.data, catalog]
	);
	const baseFile = useMemo(
		() => configuredCostSources(rawConfig.data).find(source => source.file)?.file,
		[rawConfig.data]
	);
	const customRows = useMemo(
		() =>
			inlineCostRows(
				hybrid
					? catalog.custom === undefined
						? []
						: [{ inline: catalog.custom }]
					: catalog.custom === undefined
						? sources
						: [{ inline: catalog.custom }]
			),
		[catalog.custom, hybrid, sources]
	);
	const saving = updateConfig.isPending || upsertResource.isPending;
	const [editingCustom, setEditingCustom] = useState(false);
	const [customDraft, setCustomDraft] = useState<CustomCostRow[]>(customRows);
	const [customError, setCustomError] = useState<string | null>(null);

	useEffect(() => {
		if (!editingCustom) setCustomDraft(customRows);
	}, [customRows, editingCustom]);

	async function refreshCosts() {
		// ConfigSaveButton records file overrides for useUpdateConfig, but this endpoint writes the catalog directly.
		if (hybrid && baseFile) takeHybridFileWriteOverride();
		setRefreshing(true);
		setError(null);
		setMessage(null);
		try {
			const refreshed = await refreshBaseCostsAndConfigure(updateConfig);
			if (hybrid) await catalogQuery.refetch();
			setMessage(
				tr('llmOps.costs.refreshedMessage', {
					models: formatNumber(refreshed.models),
					providers: formatNumber(refreshed.providers)
				})
			);
		} catch (err) {
			setError(err instanceof Error ? err.message : tr('llmOps.costs.refreshFailedFallback'));
		} finally {
			setRefreshing(false);
		}
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('llmOps.costs.pageTitle')}
				description={tr('llmOps.costs.pageDescription')}
				actions={
					<ConfigSaveButton
						disabled={refreshing || saving}
						allowHybridWrite={!baseFile}
						hybridFileWriteMessage={tr('llmOps.costs.hybridFileWriteMessage', {
							file: baseFile ?? ''
						})}
						onClick={() => void refreshCosts()}
					>
						<RefreshCw size={16} />
						{tr('llmOps.costs.refreshBaseCosts')}
					</ConfigSaveButton>
				}
			/>
			{configDataLoading ? (
				<StatusBanner state="loading" title={tr('llmOps.costs.loading')} />
			) : configDataError ? (
				<StatusBanner state="bad" title={tr('llmOps.shared.configApiUnavailable')}>
					{configDataError.message}
				</StatusBanner>
			) : catalogQuery.forbidden ? (
				<StatusBanner state="warn" title={tr('llmOps.costs.databaseHiddenTitle')}>
					{tr('llmOps.costs.databaseHiddenBody')}
				</StatusBanner>
			) : null}
			{error ? (
				<StatusBanner state="bad" title={tr('llmOps.costs.refreshFailedTitle')}>
					{error}
				</StatusBanner>
			) : null}
			{message ? <StatusBanner state="ok" title={message} /> : null}
			<Panel>
				<div className="editor-title">
					<div>
						<h3>{tr('llmOps.costs.catalogSourcesTitle')}</h3>
						<p>{tr('llmOps.costs.catalogSourcesDescription')}</p>
					</div>
				</div>
				{sources.length ? (
					<Table
						size="middle"
						pagination={false}
						rowKey="key"
						dataSource={sources.map((source, key) => ({ ...source, key }))}
						columns={[
							{
								title: tr('llmOps.costs.columnStorage'),
								key: 'storage',
								render: (_, source) => (
									<Tag>
										{source.storage === 'database'
											? tr('llmOps.costs.storageDatabase')
											: tr('llmOps.costs.storageFile')}
									</Tag>
								)
							},
							{
								title: tr('llmOps.costs.columnSource'),
								key: 'source',
								render: (_, source) => <code>{displaySourceLabel(source)}</code>
							},
							{
								title: tr('llmOps.costs.columnType'),
								key: 'type',
								render: (_, source) => sourceType(source)
							}
						]}
					/>
				) : !customCostsUnavailable ? (
					<EmptyState
						title={tr('llmOps.costs.embeddedCatalogTitle')}
						description={tr('llmOps.costs.embeddedCatalogDescription')}
					/>
				) : null}
			</Panel>
			<Panel>
				<div className="editor-title">
					<div>
						<h3>{tr('llmOps.costs.customCostsTitle')}</h3>
						<p>{tr('llmOps.costs.customCostsDescription')}</p>
					</div>
					<div className="button-row compact">
						{editingCustom ? (
							<>
								<Button
									disabled={saving}
									onClick={() => {
										setCustomDraft(customRows);
										setCustomError(null);
										setEditingCustom(false);
									}}
								>
									{tr('common.cancel')}
								</Button>
								<Button
									type="primary"
									loading={saving}
									disabled={customCostsUnavailable || refreshing}
									onClick={() => void saveCustomCosts()}
								>
									{tr('common.save')}
								</Button>
							</>
						) : (
							<Button disabled={customCostsUnavailable} onClick={() => setEditingCustom(true)}>
								{tr('common.edit')}
							</Button>
						)}
					</div>
				</div>
				{customError ? (
					<StatusBanner state="bad" title={tr('llmOps.costs.invalidCustomCostsTitle')}>
						{customError}
					</StatusBanner>
				) : null}
				<Table
					size="middle"
					pagination={false}
					rowKey="key"
					scroll={{ x: 920 }}
					locale={{ emptyText: tr('llmOps.costs.customCostsEmpty') }}
					dataSource={(editingCustom ? customDraft : customRows).map((row, key) => ({
						...row,
						key
					}))}
					columns={[
						...getCustomCostColumns().map(column => ({
							title: column.title,
							key: column.field,
							render: (_: unknown, row: CustomCostRow & { key: number }) =>
								editingCustom ? (
									<Input
										aria-label={column.title}
										className={column.rate ? 'cost-rate-input' : undefined}
										value={row[column.field]}
										placeholder={column.placeholder}
										onChange={event =>
											patchCustomRow(row.key, { [column.field]: event.target.value })
										}
									/>
								) : column.rate ? (
									displayRate(row[column.field])
								) : (
									row[column.field]
								)
						})),
						...(editingCustom
							? [
									{
										key: 'actions',
										onHeaderCell: () => ({
											'aria-label': tr('llmOps.shared.actionsColumnAriaLabel')
										}),
										width: 56,
										render: (_: unknown, row: CustomCostRow & { key: number }) => (
											<Button
												danger
												aria-label={tr('llmOps.costs.removeCustomCostAriaLabel')}
												icon={<Trash2 size={15} />}
												onClick={() =>
													setCustomDraft(current =>
														current.filter((_, itemIndex) => itemIndex !== row.key)
													)
												}
											/>
										)
									}
								]
							: [])
					]}
				/>
				{editingCustom ? (
					<div className="button-row custom-cost-actions">
						<Button
							icon={<Plus size={16} />}
							onClick={() => setCustomDraft(current => [...current, emptyCustomCostRow()])}
						>
							{tr('llmOps.costs.addModelCost')}
						</Button>
					</div>
				) : null}
			</Panel>
		</div>
	);

	function patchCustomRow(index: number, patch: Partial<CustomCostRow>) {
		setCustomDraft(current =>
			current.map((row, itemIndex) => (itemIndex === index ? { ...row, ...patch } : row))
		);
	}

	async function saveCustomCosts() {
		setCustomError(null);
		const validationError = validateCustomRows(customDraft);
		if (validationError) {
			setCustomError(validationError);
			return;
		}
		try {
			await upsertResource.mutateAsync({
				kind: 'modelCatalog',
				value: {
					...catalog,
					custom: inlineCatalog(customDraft)
				}
			});
			setEditingCustom(false);
		} catch (err) {
			setCustomError(err instanceof Error ? err.message : tr('llmOps.costs.saveFailedFallback'));
		}
	}
}

function databaseCostSources(catalog: { base?: unknown; custom?: unknown }): DisplayCostSource[] {
	const sources: DisplayCostSource[] = [];
	if (catalog.base !== undefined) {
		sources.push({
			inline: catalog.base,
			storage: 'database',
			labelKind: 'base'
		});
	}
	if (catalog.custom !== undefined) {
		sources.push({
			inline: catalog.custom,
			storage: 'database',
			labelKind: 'custom'
		});
	}
	return sources;
}

function fileCostSource(source: CostCatalogSource): DisplayCostSource {
	return {
		...source,
		storage: 'file',
		labelKind: source.file ? 'file' : 'inline' in source ? 'inline' : 'unknown',
		filePath: source.file
	};
}

function displaySourceLabel(source: DisplayCostSource) {
	if (source.labelKind === 'file' && source.filePath) return source.filePath;
	if (source.labelKind === 'base') return tr('llmOps.costs.baseCatalogLabel');
	if (source.labelKind === 'custom') return tr('llmOps.costs.customOverridesLabel');
	if (source.labelKind === 'inline') return tr('llmOps.costs.customInlineOverlay');
	return tr('llmOps.costs.unknownSource');
}

function sourceType(source: CostCatalogSource) {
	if (source.file) return tr('llmOps.costs.sourceTypeFile');
	if ('inline' in source) return tr('llmOps.costs.sourceTypeInline');
	return tr('llmOps.costs.sourceTypeUnknown');
}

function emptyCustomCostRow(): CustomCostRow {
	return {
		provider: '',
		model: '',
		input: '',
		output: '',
		cacheRead: '',
		cacheWrite: ''
	};
}

function inlineCostRows(sources: CostCatalogSource[]): CustomCostRow[] {
	const rows: CustomCostRow[] = [];
	for (const source of sources) {
		if (!('inline' in source)) continue;
		const providers = record(source.inline)?.providers;
		for (const [providerName, provider] of Object.entries(record(providers))) {
			const models = record(provider).models;
			for (const [modelName, model] of Object.entries(record(models))) {
				const rates = record(model).rates;
				rows.push({
					provider: providerName,
					model: modelName,
					input: stringValue(record(rates).input),
					output: stringValue(record(rates).output),
					cacheRead: stringValue(record(rates).cacheRead),
					cacheWrite: stringValue(record(rates).cacheWrite)
				});
			}
		}
	}
	return rows.sort(
		(a, b) => a.provider.localeCompare(b.provider) || a.model.localeCompare(b.model)
	);
}

function inlineCatalog(rows: CustomCostRow[]) {
	const providers: Record<string, { models: Record<string, { rates: Record<string, string> }> }> =
		{};
	for (const row of rows) {
		const provider = row.provider.trim();
		const model = row.model.trim();
		if (!provider || !model) continue;
		const rates = cleanRates({
			input: row.input,
			output: row.output,
			cacheRead: row.cacheRead,
			cacheWrite: row.cacheWrite
		});
		if (!Object.keys(rates).length) continue;
		providers[provider] = providers[provider] ?? { models: {} };
		providers[provider].models[model] = { rates };
	}
	return { providers };
}

function cleanRates(rates: Record<string, string>) {
	return Object.fromEntries(
		Object.entries(rates)
			.map(([key, value]) => [key, value.trim()])
			.filter(([, value]) => value)
	);
}

function validateCustomRows(rows: CustomCostRow[]) {
	for (const row of rows) {
		const hasAny = Object.values(row).some(value => value.trim());
		if (!hasAny) continue;
		if (!row.provider.trim()) return tr('llmOps.costs.validationProviderRequired');
		if (!row.model.trim()) return tr('llmOps.costs.validationModelRequired');
		const rates = [row.input, row.output, row.cacheRead, row.cacheWrite].filter(value =>
			value.trim()
		);
		if (!rates.length)
			return tr('llmOps.costs.validationRateRequired', {
				provider: row.provider,
				model: row.model
			});
		for (const rate of rates) {
			if (!/^\d+(\.\d{1,6})?$/.test(rate.trim()))
				return tr('llmOps.costs.validationInvalidRate', { rate });
		}
	}
	return null;
}

function displayRate(value: string) {
	return value || '—';
}

function record(value: unknown): Record<string, unknown> {
	return value && typeof value === 'object' && !Array.isArray(value)
		? (value as Record<string, unknown>)
		: {};
}

function stringValue(value: unknown) {
	return typeof value === 'string' || typeof value === 'number' ? String(value) : '';
}
