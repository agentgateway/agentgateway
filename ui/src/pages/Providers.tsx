import { Button, Input, Table, Tag } from 'antd';
import { Bot, Pencil, Plus, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';
import { useState } from 'react';

import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import {
	ButtonLink,
	ConfirmDialog,
	Drawer,
	EmptyState,
	Field,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import {
	invalidProviderApiKey,
	isDatabaseConfigResource,
	makeEmptyLlmProvider,
	providerDisplayName,
	providerLabel
} from '@/config';
import { useStickyQueryParam } from '@/drawerRouteState';
import {
	resetFinishedSaves,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRuntimeInfo,
	useUpsertConfigResource
} from '@/hooks';
import { tr, translateBackendError } from '@/i18n';
import { ProviderConfigEditor } from '@/pages/models/ProviderConfigEditor';
import { cleanEmpty } from '@/policies/policyUtils';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type { LlmModel, LlmProvider, ProviderName } from '@/types';

export function ProvidersPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const providerQuery = useConfigResourcesByKind('llm.provider');
	const modelQuery = useConfigResourcesByKind('llm.model');
	const resources = providerQuery.data?.resources;
	const providers = resources?.map(resource => resource.value) ?? [];
	const models = modelQuery.data?.resources.map(resource => resource.value) ?? [];
	const isLoading = runtime.isLoading || providerQuery.isLoading || modelQuery.isLoading;
	const error = runtime.error ?? providerQuery.error ?? modelQuery.error;
	const upsertResource = useUpsertConfigResource();
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const [editing, setEditing] = useState<{
		previousName?: string;
		provider: LlmProvider;
	} | null>(null);
	const [deletingProvider, setDeletingProvider] = useState<string | null>(null);
	const [providerDrawer, setProviderDrawer] = useStickyQueryParam('provider');
	const linkedProvider =
		providerDrawer && providerDrawer !== 'new'
			? providers.find(provider => provider.name === providerDrawer)
			: null;
	const activeEditing =
		editing ??
		(providerDrawer === 'new'
			? { provider: makeEmptyLlmProvider() }
			: linkedProvider
				? {
						previousName: linkedProvider.name,
						provider: structuredClone(linkedProvider)
					}
				: null);
	const editingDatabaseProvider = Boolean(
		hybrid &&
			activeEditing &&
			(!activeEditing.previousName ||
				isDatabaseConfigResource(resources, 'llm.provider', activeEditing.previousName))
	);

	const editingRow = useLoadedRow(resources, 'llm.provider', activeEditing?.previousName);
	const deletingRow = useLoadedRow(resources, 'llm.provider', deletingProvider ?? undefined);

	function openNewProvider() {
		resetSaves();
		setEditing(null);
		setProviderDrawer('new');
	}

	function openEditProvider(provider: LlmProvider) {
		resetSaves();
		setEditing(null);
		setProviderDrawer(provider.name);
	}

	function closeProviderEditor() {
		resetSaves();
		setEditing(null);
		setProviderDrawer(null, 'replace');
	}

	const saving = upsertResource.isPending || deleteResource.isPending;
	const rawSaveError = upsertResource.error?.message ?? deleteResource.error?.message ?? null;
	const saveError = rawSaveError ? translateBackendError(rawSaveError) : null;
	const editorSaveError = upsertResource.error?.message
		? translateBackendError(upsertResource.error.message)
		: undefined;
	const saved = upsertResource.isSuccess || deleteResource.isSuccess;

	function resetSaves() {
		resetFinishedSaves(upsertResource, deleteResource);
	}

	function databaseBacked(provider: LlmProvider) {
		return isDatabaseConfigResource(resources, 'llm.provider', provider.name);
	}

	function saveProvider(provider: LlmProvider, previousName?: string) {
		upsertResource.mutate(
			{ kind: 'llm.provider', value: provider, previousId: previousName, row: editingRow },
			{ onSuccess: closeProviderEditor }
		);
	}

	function deleteProvider(name: string) {
		deleteResource.mutate(
			{ kind: 'llm.provider', id: name, row: deletingRow },
			{
				onSuccess: () => setDeletingProvider(null)
			}
		);
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('models.providers.title')}
				description={tr('models.providers.description')}
				actions={
					<Button type="primary" icon={<Plus size={16} />} onClick={openNewProvider}>
						{tr('models.providers.addProvider')}
					</Button>
				}
			/>

			{saveError && !activeEditing ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{saved ? <StatusBanner state="ok" title={tr('models.status.configurationSaved')} /> : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title={tr('models.providers.loading')} />
				) : error ? (
					<StatusBanner state="bad" title={tr('models.status.configApiUnavailable')}>
						{translateBackendError(error.message)}
					</StatusBanner>
				) : providerQuery.forbidden ? (
					<EmptyState
						title={tr('models.providers.hiddenTitle')}
						description={tr('models.providers.hiddenDescription')}
					/>
				) : providers.length === 0 ? (
					<EmptyState
						title={tr('models.providers.emptyTitle')}
						description={tr('models.providers.emptyDescription')}
						action={
							<Button type="primary" icon={<Plus size={16} />} onClick={openNewProvider}>
								{tr('models.providers.addProvider')}
							</Button>
						}
					/>
				) : (
					<div className="table-wrap">
						<Table<LlmProvider>
							size="middle"
							rowKey="name"
							dataSource={providers}
							pagination={false}
							columns={[
								{ title: tr('models.table.name'), dataIndex: 'name', className: 'strong' },
								...(hybrid
									? [
											{
												title: tr('models.table.source'),
												key: 'source',
												render: (_: unknown, provider: LlmProvider) => (
													<Tag>
														{databaseBacked(provider)
															? tr('models.source.database')
															: tr('models.source.file')}
													</Tag>
												)
											}
										]
									: []),
								{
									title: tr('models.table.provider'),
									key: 'provider',
									render: (_, provider) => (
										<ProviderBadge provider={providerLabel(provider.provider) as ProviderName} />
									)
								},
								{
									title: tr('models.providers.tableUpstreamModel'),
									key: 'model',
									render: (_, provider) => provider.params?.model || tr('models.upstream.incoming')
								},
								{
									title: tr('models.providers.tableUsedBy'),
									key: 'usage',
									render: (_, provider) => {
										if (modelQuery.forbidden) return '—';
										const usage = providerUsage(provider.name, models).length;
										return usage ? (
											<Tag color="success">
												{tr('models.providers.usedByModelCount', { count: usage })}
											</Tag>
										) : (
											<Tag>{tr('models.providers.unused')}</Tag>
										);
									}
								},
								{
									key: 'actions',
									align: 'right',
									onHeaderCell: () => ({ 'aria-label': tr('models.table.actions') }),
									render: (_, provider) => {
										// Usage is unknown when the models are hidden, so the provider counts as referenced.
										const used =
											modelQuery.forbidden || providerUsage(provider.name, models).length > 0;
										const fileOwned = hybrid && !databaseBacked(provider);
										return (
											<div className="row-actions">
												<Tooltip content={tr('models.providers.addModelUsingTooltip')}>
													<ButtonLink
														color="default"
														variant="outlined"
														aria-label={tr('models.providers.addModelUsingAria')}
														icon={<Bot size={16} />}
														to="/llm/models"
														search={{ provider: provider.name }}
													/>
												</Tooltip>
												<Tooltip content={tr('models.providers.editProvider')}>
													<Button
														aria-label={tr('models.providers.editProvider')}
														icon={<Pencil size={16} />}
														onClick={() => openEditProvider(provider)}
													/>
												</Tooltip>
												<Tooltip
													content={
														used
															? tr('models.providers.referencedByModels')
															: fileOwned
																? tr('models.providers.fileOwnedCannotDelete')
																: tr('models.providers.deleteProvider')
													}
												>
													<Button
														danger
														aria-label={tr('models.providers.deleteProvider')}
														icon={<Trash2 size={16} />}
														disabled={used || saving || fileOwned}
														onClick={() => setDeletingProvider(provider.name)}
													/>
												</Tooltip>
											</div>
										);
									}
								}
							]}
						/>
					</div>
				)}
			</Panel>

			{activeEditing ? (
				<ProviderEditor
					key={activeEditing.previousName ?? 'new'}
					initial={activeEditing.provider}
					databaseBacked={editingDatabaseProvider}
					previousName={activeEditing.previousName}
					help={help}
					saving={saving}
					saveError={editorSaveError}
					onCancel={closeProviderEditor}
					onSave={saveProvider}
				/>
			) : null}
			{deletingProvider ? (
				<ConfirmDialog
					title={tr('models.providers.deleteTitle')}
					destructive
					confirmLabel={tr('models.providers.deleteProvider')}
					confirmDisabled={saving}
					onCancel={() => setDeletingProvider(null)}
					onConfirm={() => deleteProvider(deletingProvider)}
				>
					<p>
						{renderWithElement(
							tr('models.delete.confirmBody', { name: deleteNameSlot }),
							deleteNameSlot,
							<strong>{deletingProvider}</strong>
						)}
					</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function ProviderEditor(props: {
	initial: LlmProvider;
	databaseBacked: boolean;
	previousName?: string;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string;
	onCancel: () => void;
	onSave: (provider: LlmProvider, previousName?: string) => void;
}) {
	const [provider, setProvider] = useState<LlmProvider>(props.initial);
	const [initialDraft] = useState(() => JSON.stringify(props.initial));
	const [saveAttempted, setSaveAttempted] = useState(false);
	const merged = useMergedEdits(
		props.previousName ? props.initial : undefined,
		cleanEmpty(provider) as LlmProvider | undefined,
		['$defs', 'LocalLLMProvider']
	);
	const preview = merged.value;
	const invalidApiKey = invalidProviderApiKey(provider.params?.apiKey);
	const providerApiKeyError =
		saveAttempted && invalidApiKey ? tr('models.validation.apiKeyRequired') : null;

	function save() {
		setSaveAttempted(true);
		if (invalidApiKey) return;
		props.onSave(preview ?? provider, props.previousName);
	}

	function validateBeforeDiff() {
		setSaveAttempted(true);
		if (!provider.name.trim()) return false;
		if (invalidApiKey) return false;
		return true;
	}

	return (
		<Drawer
			title={
				props.previousName
					? tr('models.providers.editProvider')
					: tr('models.providers.addProvider')
			}
			onClose={props.onCancel}
			dirty={JSON.stringify(provider) !== initialDraft}
			saving={props.saving}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalLLMProvider'],
				value: () => preview ?? provider,
				onChange: value => {
					setProvider(value as LlmProvider);
					merged.reset(value);
				},
				empty: makeEmptyLlmProvider()
			}}
			footer={requestClose => (
				<ConfigDiffSaveActions
					allowHybridWrite={props.databaseBacked}
					resourceDiff={{
						original: props.previousName ? props.initial : {},
						modified: preview ?? {}
					}}
					diffTitle={tr('models.providers.diffTitle')}
					saveLabel={tr('models.providers.saveProvider')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={validateBeforeDiff}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid">
				<Field
					label={tr('models.providers.name')}
					path="name"
					tooltip={props.help.field<LlmProvider>(
						'LocalLLMProvider',
						'name',
						tr('models.providers.nameTooltip')
					)}
				>
					<Input
						value={provider.name}
						onChange={event => setProvider({ ...provider, name: event.target.value })}
						placeholder="openai-prod"
					/>
				</Field>
			</div>

			<ProviderConfigEditor
				provider={provider.provider}
				params={provider.params}
				auth={provider.defaults?.auth}
				help={props.help}
				apiKeyError={providerApiKeyError}
				onProviderChange={(nextProvider, params) =>
					setProvider(current => ({
						...current,
						provider: nextProvider,
						params
					}))
				}
				onParamsChange={params => setProvider(current => ({ ...current, params }))}
				onAuthChange={auth =>
					setProvider(current => ({
						...current,
						defaults: auth
							? { ...(current.defaults ?? {}), auth }
							: removeProviderAuth(current.defaults)
					}))
				}
			/>
		</Drawer>
	);
}

function removeProviderAuth(defaults: LlmProvider['defaults']) {
	if (!defaults) return null;
	const next = { ...defaults, auth: null };
	return Object.values(next).some(value => value !== null && value !== undefined) ? next : null;
}

function ProviderBadge(props: { provider: ProviderName }) {
	return (
		<Tag className="provider-badge" icon={<ProviderIcon provider={props.provider} />}>
			{providerDisplayName(props.provider)}
		</Tag>
	);
}

function providerUsage(providerName: string, models: LlmModel[]) {
	return models.filter(
		model =>
			typeof model.provider === 'object' &&
			'reference' in model.provider &&
			model.provider.reference === providerName
	);
}

const deleteNameSlot = '__AGW_DELETE_NAME__';

function renderWithElement(text: string, marker: string, element: ReactNode) {
	const index = text.indexOf(marker);
	if (index < 0) return text;
	return (
		<>
			{text.slice(0, index)}
			{element}
			{text.slice(index + marker.length)}
		</>
	);
}
