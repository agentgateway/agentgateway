import { createLink } from '@tanstack/react-router';
import { Button, Input, InputNumber, Table, Tag } from 'antd';
import {
	Activity,
	FileText,
	GitBranch,
	Pencil,
	Play,
	Plus,
	ShieldCheck,
	SlidersHorizontal,
	Trash2
} from 'lucide-react';
import type { ReactNode } from 'react';
import { useEffect, useMemo, useState } from 'react';

import { CatalogModelSelector } from '@/components/CatalogModelSelector';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import {
	LostFieldsWarning,
	UnsupportedInForm,
	useMergedEdits,
	useRowKeys
} from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import {
	ButtonLink,
	ConfirmDialog,
	Drawer,
	Dropdown,
	EmptyState,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	SegmentedControl,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { WildcardModelSelector } from '@/components/WildcardModelSelector';
import {
	invalidProviderApiKey,
	isDatabaseConfigResource,
	makeEmptyModel,
	makeEmptyVirtualModel,
	modelIdentity,
	modelWarnings,
	providerDisplayName,
	providerLabel,
	providerReferenceName
} from '@/config';
import type {
	LocalLLMConditionalRouting,
	LocalLLMConditionalTarget,
	LocalLLMFailoverRouting,
	LocalLLMParams,
	LocalLLMWeightedRouting
} from '@/gateway-config';
import {
	resetFinishedSaves,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRuntimeInfo,
	useUpsertConfigResource
} from '@/hooks';
import { tr, translateBackendError } from '@/i18n';
import { modelLabel, modelOptionValue, modelSubtitle } from '@/modelLabel';
import {
	catalogProviderName,
	concreteModelName,
	isWildcardModelName,
	selectedConfiguredModelName
} from '@/modelResolution';
import { DumpModelsView } from '@/pages/models/DumpModelsView';
import { ModelMatchesEditor, normalizeMatches } from '@/pages/models/ModelMatchesEditor';
import {
	HeaderModifierEditor,
	HealthPolicyEditor,
	headerModifierSummary,
	healthSummary,
	PromptCachingEditor,
	promptCachingSummary,
	YamlMappingEditor
} from '@/pages/models/ModelPolicyEditors';
import {
	clearModelSearch,
	type ModelHash,
	modelFromProviderReference,
	modelHashFromUrl,
	providerFromUrl,
	setModelHash
} from '@/pages/models/modelRouteState';
import { ProviderConfigEditor } from '@/pages/models/ProviderConfigEditor';
import {
	defaultVirtualTargetModel,
	failoverTargetGroups,
	isIncompleteWildcardTarget,
	modelTargetOptions,
	virtualModelStrategy,
	virtualModelSummary
} from '@/pages/models/virtualModelUtils';
import { ReadonlyModeBanner } from '@/pages/traffic/TrafficConfigDumpPanel';
import { AuthorizationPolicyEditor } from '@/policies/AuthorizationPolicyEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, parseYamlText, toYamlText } from '@/policies/policyUtils';
import type { AuthorizationDraft } from '@/policies/types';
import { randomUuid } from '@/randomUuid';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type { LlmModel, LlmProvider, LlmVirtualModel, ProviderName } from '@/types';

const TagLink = createLink(Tag);

type ModelRow =
	| { kind: 'model'; model: LlmModel; source: 'file' | 'database' }
	| { kind: 'virtual'; model: LlmVirtualModel; source: 'file' | 'database' };
type VirtualRoutingStrategy = 'weighted' | 'failover' | 'conditional';
type ConditionalVirtualTarget = NonNullable<
	LlmVirtualModel['routing']['conditional']
>['targets'][number];
type FailoverVirtualTarget = NonNullable<LlmVirtualModel['routing']['failover']>['targets'][number];

export function ModelsPage() {
	const mode = useConfigDumpMode();
	if (mode.isLoading) {
		return (
			<div className="page-stack">
				<PageHeader title={tr('models.page.title')} description={tr('models.page.description')} />
				<Panel>
					<StatusBanner state="loading" title={tr('models.page.detectingMode')} />
				</Panel>
			</div>
		);
	}
	if (mode.data?.mode === 'dump') {
		return (
			<div className="page-stack">
				<PageHeader
					title={tr('models.page.title')}
					description={tr('models.page.dumpDescription')}
				/>
				<ReadonlyModeBanner />
				<DumpModelsView models={mode.data.dump.models ?? []} />
			</div>
		);
	}
	return <ModelsEditorPage />;
}

function ModelsEditorPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const modelQuery = useConfigResourcesByKind('llm.model');
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel');
	const providerQuery = useConfigResourcesByKind('llm.provider');
	const modelResources = modelQuery.data?.resources;
	const virtualModelResources = virtualModelQuery.data?.resources;
	const providerResources = providerQuery.data?.resources;
	const models = useMemo(
		() => modelResources?.map(resource => resource.value) ?? [],
		[modelResources]
	);
	const virtualModels = useMemo(
		() => virtualModelResources?.map(resource => resource.value) ?? [],
		[virtualModelResources]
	);
	const providers = useMemo(
		() => providerResources?.map(resource => resource.value) ?? [],
		[providerResources]
	);
	const isLoading =
		runtime.isLoading ||
		modelQuery.isLoading ||
		virtualModelQuery.isLoading ||
		providerQuery.isLoading;
	const error = runtime.error ?? modelQuery.error ?? virtualModelQuery.error ?? providerQuery.error;
	const upsertResource = useUpsertConfigResource();
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const [editing, setEditing] = useState<{
		previousId?: string;
		model: LlmModel;
	} | null>(() => {
		const provider = providerFromUrl();
		return provider ? { model: modelFromProviderReference(provider) } : null;
	});
	const [editingVirtual, setEditingVirtual] = useState<{
		previousName?: string;
		model: LlmVirtualModel;
	} | null>(null);
	const [deleting, setDeleting] = useState<{
		kind: 'model' | 'virtual model';
		id: string;
		name: string;
	} | null>(null);
	const [modelHash, setModelHashState] = useState<ModelHash | null>(() => modelHashFromUrl());
	const hashEditModel =
		modelHash?.kind === 'edit'
			? (models.find(model => modelIdentity(model) === modelHash.modelId) ??
				models.find(model => model.name === modelHash.modelId) ??
				null)
			: null;
	const activeEditing =
		editing ??
		(modelHash?.kind === 'add' && modelHash.type === 'model'
			? { model: makeEmptyModel() }
			: null) ??
		(hashEditModel
			? {
					previousId: modelIdentity(hashEditModel),
					model: structuredClone(hashEditModel)
				}
			: null);
	const activeVirtualEditing =
		editingVirtual ??
		(modelHash?.kind === 'add' && modelHash.type === 'virtual'
			? { model: makeEmptyVirtualModel(defaultVirtualTargetModel(models)) }
			: null);
	const editingDatabaseModel = Boolean(
		hybrid &&
			activeEditing &&
			(!activeEditing.previousId ||
				isDatabaseConfigResource(modelResources, 'llm.model', activeEditing.previousId))
	);
	const editingDatabaseVirtualModel = Boolean(
		hybrid &&
			activeVirtualEditing &&
			(!activeVirtualEditing.previousName ||
				isDatabaseConfigResource(
					virtualModelResources,
					'llm.virtualModel',
					activeVirtualEditing.previousName
				))
	);
	const editingRow = useLoadedRow(modelResources, 'llm.model', activeEditing?.previousId);
	const editingVirtualRow = useLoadedRow(
		virtualModelResources,
		'llm.virtualModel',
		activeVirtualEditing?.previousName
	);
	const deletingRow = useLoadedRow(
		deleting?.kind === 'model' ? modelResources : virtualModelResources,
		deleting?.kind === 'model' ? 'llm.model' : 'llm.virtualModel',
		deleting?.id
	);
	const modelRows: ModelRow[] = [
		...(modelResources ?? []).map(({ source, value }) => ({
			kind: 'model' as const,
			model: value,
			source
		})),
		...(virtualModelResources ?? []).map(({ source, value }) => ({
			kind: 'virtual' as const,
			model: value,
			source
		}))
	];

	useEffect(() => {
		function syncSelectedFromUrl() {
			resetFinishedSaves(upsertResource, deleteResource);
			setEditing(null);
			setEditingVirtual(null);
			setModelHashState(modelHashFromUrl());
		}
		window.addEventListener('hashchange', syncSelectedFromUrl);
		window.addEventListener('popstate', syncSelectedFromUrl);
		return () => {
			window.removeEventListener('hashchange', syncSelectedFromUrl);
			window.removeEventListener('popstate', syncSelectedFromUrl);
		};
	}, [deleteResource, upsertResource]);

	const saving = upsertResource.isPending || deleteResource.isPending;
	const rawSaveError = upsertResource.error?.message ?? deleteResource.error?.message ?? null;
	const saveError = rawSaveError ? translateBackendError(rawSaveError) : null;
	const saved = upsertResource.isSuccess || deleteResource.isSuccess;

	function openModelEditor(model: LlmModel) {
		resetSaves();
		setEditing(null);
		setModelHashState({ kind: 'edit', modelId: modelIdentity(model) });
		setModelHash({ kind: 'edit', modelId: modelIdentity(model) }, 'push');
	}

	function openNewModel() {
		resetSaves();
		clearModelSearch();
		setModelHashState(null);
		setEditing(null);
		setModelHashState({ kind: 'add', type: 'model' });
		setModelHash({ kind: 'add', type: 'model' }, 'push');
	}

	function openNewVirtualModel() {
		resetSaves();
		clearModelSearch();
		setEditingVirtual(null);
		setModelHashState({ kind: 'add', type: 'virtual' });
		setModelHash({ kind: 'add', type: 'virtual' }, 'push');
	}

	function closeModelEditor() {
		resetSaves();
		setEditing(null);
		clearModelSearch();
		if (modelHash?.kind === 'edit' || (modelHash?.kind === 'add' && modelHash.type === 'model')) {
			setModelHashState(null);
			setModelHash(null, 'replace');
		}
	}

	function closeVirtualModelEditor() {
		resetSaves();
		setEditingVirtual(null);
		if (modelHash?.kind === 'add' && modelHash.type === 'virtual') {
			setModelHashState(null);
			setModelHash(null, 'replace');
		}
	}

	function resetSaves() {
		resetFinishedSaves(upsertResource, deleteResource);
	}

	function saveModel(model: LlmModel, previousId?: string) {
		if (hybrid) model.id ??= randomUuid();
		upsertResource.mutate(
			{ kind: 'llm.model', value: model, previousId, row: editingRow },
			{ onSuccess: closeModelEditor }
		);
	}

	function deleteModel(id: string) {
		deleteResource.mutate(
			{ kind: 'llm.model', id, row: deletingRow },
			{
				onSuccess: () => setDeleting(null)
			}
		);
	}

	function saveVirtualModel(model: LlmVirtualModel, previousName?: string) {
		upsertResource.mutate(
			{ kind: 'llm.virtualModel', value: model, previousId: previousName, row: editingVirtualRow },
			{ onSuccess: closeVirtualModelEditor }
		);
	}

	function deleteVirtualModel(name: string) {
		deleteResource.mutate(
			{ kind: 'llm.virtualModel', id: name, row: deletingRow },
			{
				onSuccess: () => setDeleting(null)
			}
		);
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('models.page.title')}
				description={tr('models.page.description')}
				actions={
					<div className="button-row">
						<Button icon={<GitBranch size={16} />} onClick={openNewVirtualModel}>
							{tr('models.actions.addVirtualModel')}
						</Button>
						<Button type="primary" icon={<Plus size={16} />} onClick={openNewModel}>
							{tr('models.actions.addModel')}
						</Button>
					</div>
				}
			/>

			{saveError && !activeEditing && !activeVirtualEditing ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{saved ? <StatusBanner state="ok" title={tr('models.status.configurationSaved')} /> : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title={tr('models.status.loadingModels')} />
				) : error ? (
					<StatusBanner state="bad" title={tr('models.status.configApiUnavailable')}>
						{translateBackendError(error.message)}
					</StatusBanner>
				) : modelQuery.forbidden && virtualModelQuery.forbidden ? (
					<EmptyState
						title={tr('models.empty.hiddenTitle')}
						description={tr('models.empty.hiddenDescription')}
					/>
				) : modelRows.length === 0 ? (
					<EmptyState
						title={tr('models.empty.title')}
						description={tr('models.empty.description')}
						action={
							<div className="button-row">
								<Button type="primary" icon={<Plus size={16} />} onClick={openNewModel}>
									{tr('models.actions.addModel')}
								</Button>
								<Button icon={<GitBranch size={16} />} onClick={openNewVirtualModel}>
									{tr('models.actions.addVirtualModel')}
								</Button>
							</div>
						}
					/>
				) : (
					<div className="table-wrap">
						<Table<ModelRow>
							size="middle"
							rowKey={row =>
								row.kind === 'virtual'
									? `virtual:${row.model.name}`
									: `model:${row.model.id ?? modelOptionValue(models, models.indexOf(row.model))}`
							}
							dataSource={modelRows}
							pagination={false}
							columns={[
								{
									title: tr('models.table.name'),
									key: 'name',
									className: 'strong',
									render: (_, row) => {
										if (row.kind === 'virtual') return row.model.name;
										const subtitle = modelSubtitle(row.model);
										return (
											<>
												{modelLabel(row.model)}
												{subtitle ? <div className="model-name-pattern">{subtitle}</div> : null}
											</>
										);
									}
								},
								...(hybrid
									? [
											{
												title: tr('models.table.source'),
												key: 'source',
												render: (_: unknown, row: ModelRow) => (
													<Tag>
														{row.source === 'database'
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
									render: (_, row) =>
										row.kind === 'virtual' ? (
											<Tag className="provider-badge" icon={<GitBranch size={14} />}>
												{tr('models.badge.virtual')}
											</Tag>
										) : (
											<ModelProviderBadge model={row.model} providers={providers} />
										)
								},
								{
									title: tr('models.table.outgoingModel'),
									key: 'outgoing',
									render: (_, row) =>
										row.kind === 'virtual'
											? virtualModelSummary(row.model)
											: row.model.params?.model || tr('models.upstream.incoming')
								},
								{
									title: tr('models.table.policyState'),
									key: 'policy',
									render: (_, row) =>
										row.kind === 'virtual' ? (
											<Tag color="success">{virtualModelStrategy(row.model)}</Tag>
										) : (
											<ModelPolicyState
												model={row.model}
												warnings={modelWarnings(row.model).length}
											/>
										)
								},
								{
									key: 'actions',
									align: 'right',
									onHeaderCell: () => ({ 'aria-label': tr('models.table.actions') }),
									render: (_, row) => {
										const fileOwned = hybrid && row.source === 'file';
										return (
											<div className="row-actions">
												<Tooltip content={tr('models.actions.openInPlayground')}>
													<ButtonLink
														color="default"
														variant="outlined"
														aria-label={tr('models.actions.openInPlayground')}
														icon={<Play size={16} />}
														to="/llm/playground"
														search={{
															model:
																row.kind === 'virtual'
																	? row.model.name
																	: modelOptionValue(models, models.indexOf(row.model))
														}}
													/>
												</Tooltip>
												<Tooltip content={tr('models.actions.editModel')}>
													<Button
														aria-label={tr('models.actions.editModel')}
														icon={<Pencil size={16} />}
														onClick={() =>
															row.kind === 'virtual'
																? setEditingVirtual({
																		previousName: row.model.name,
																		model: structuredClone(row.model)
																	})
																: openModelEditor(row.model)
														}
													/>
												</Tooltip>
												<Tooltip
													content={
														fileOwned
															? tr('models.actions.fileOwnedCannotDelete')
															: tr('models.actions.deleteModel')
													}
												>
													<Button
														danger
														aria-label={tr('models.actions.deleteModel')}
														icon={<Trash2 size={16} />}
														disabled={saving || fileOwned}
														onClick={() =>
															setDeleting(
																row.kind === 'virtual'
																	? {
																			kind: 'virtual model',
																			id: row.model.name,
																			name: row.model.name
																		}
																	: {
																			kind: 'model',
																			id: modelIdentity(row.model),
																			name: row.model.name
																		}
															)
														}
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
				<ModelEditor
					key={activeEditing.previousId ?? 'new'}
					previousId={activeEditing.previousId}
					initial={activeEditing.model}
					databaseBacked={editingDatabaseModel}
					providers={providers}
					help={help}
					saving={saving}
					saveError={saveError}
					onCancel={closeModelEditor}
					onSave={saveModel}
				/>
			) : null}
			{activeVirtualEditing && !isLoading ? (
				<VirtualModelEditor
					key={activeVirtualEditing.previousName ?? 'new'}
					previousName={activeVirtualEditing.previousName}
					initial={activeVirtualEditing.model}
					databaseBacked={editingDatabaseVirtualModel}
					baseModels={models}
					virtualModels={virtualModels}
					providers={providers}
					help={help}
					saving={saving}
					saveError={saveError}
					onCancel={closeVirtualModelEditor}
					onSave={saveVirtualModel}
				/>
			) : null}
			{deleting ? (
				<ConfirmDialog
					title={
						deleting.kind === 'virtual model'
							? tr('models.delete.virtualModelTitle')
							: tr('models.delete.modelTitle')
					}
					destructive
					confirmLabel={
						deleting.kind === 'virtual model'
							? tr('models.delete.virtualModelConfirm')
							: tr('models.delete.modelConfirm')
					}
					confirmDisabled={saving}
					onCancel={() => setDeleting(null)}
					onConfirm={() =>
						deleting.kind === 'virtual model'
							? deleteVirtualModel(deleting.id)
							: deleteModel(deleting.id)
					}
				>
					<p>
						{renderWithElement(
							tr('models.delete.confirmBody', { name: deleteNameSlot }),
							deleteNameSlot,
							<strong>{deleting.name}</strong>
						)}
					</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

type ModelForm = ReturnType<typeof modelFormFrom>;

// The form state for a model: from the saved config, or from raw mode. A model
// without a name matches its provider's default name until one is entered.
function modelFormFrom(model: LlmModel) {
	return {
		// The model itself, for which policy sections start open.
		source: model,
		model:
			model.name || !model.provider
				? model
				: { ...model, name: defaultIncomingModelMatch(model.provider) },
		autoModelMatch: !model.name,
		upstreamMode: initialUpstreamMode(model),
		explicitModel: model.params?.model ?? '',
		customModelExpression: model.transformation?.model ?? 'llmRequest.model',
		transformation: expressionMap(model.transformation),
		finalTransformation: expressionMap(model.finalTransformation),
		health: model.health ?? null,
		defaultsText: optionalMappingYamlText(model.defaults),
		overridesText: optionalMappingYamlText(model.overrides),
		requestHeaders: model.requestHeaders ?? null,
		responseHeaders: model.responseHeaders ?? null,
		promptCaching: model.promptCaching ?? null,
		authorization: (model.authorization as AuthorizationDraft | null) ?? null
	};
}

function ModelEditor(props: {
	initial: LlmModel;
	databaseBacked: boolean;
	providers: LlmProvider[];
	previousId?: string;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string | null;
	onCancel: () => void;
	onSave: (model: LlmModel, previousId?: string) => void;
}) {
	const [form, setForm] = useState(() => modelFormFrom(props.initial));
	const [initialForm] = useState(form);
	const {
		source,
		model,
		upstreamMode,
		explicitModel,
		customModelExpression,
		transformation,
		finalTransformation,
		health,
		defaultsText,
		overridesText,
		requestHeaders,
		responseHeaders,
		promptCaching,
		authorization
	} = form;
	const [policyError, setPolicyError] = useState<string | null>(null);
	const [saveAttempted, setSaveAttempted] = useState(false);
	const warnings = modelWarnings(model);
	const invalidApiKey = invalidProviderApiKey(model.params?.apiKey);
	const providerApiKeyError =
		saveAttempted && invalidApiKey ? tr('models.validation.apiKeyRequired') : null;
	const policyPatch = buildModelPolicyPatch({
		transformation,
		finalTransformation,
		health,
		defaultsText,
		overridesText,
		requestHeaders,
		responseHeaders,
		promptCaching,
		authorization
	});
	// The gateway applies the transformation to a fixed model, which the form's
	// single upstream model choice cannot show.
	const fixedAndTransformed = Boolean(source.params?.model && source.transformation?.model);
	const built = fixedAndTransformed
		? source
		: (cleanEmpty(
				applyUpstreamMode(
					{
						...model,
						...policyPatch.value,
						matches: normalizeMatches(model.matches)
					},
					upstreamMode,
					explicitModel,
					customModelExpression
				)
			) as LlmModel | undefined);
	const merged = useMergedEdits(props.previousId ? props.initial : undefined, built, [
		'$defs',
		'LocalLLMModels'
	]);
	const preview = merged.value;
	const providerSelected = Boolean(model.provider);

	function update(patch: Partial<ModelForm>) {
		setForm(current => ({ ...current, ...patch }));
	}

	function save() {
		setSaveAttempted(true);
		if (!preview?.provider) return;
		if (invalidApiKey) return;
		if (policyPatch.error) {
			setPolicyError(policyPatch.error);
			return;
		}
		setPolicyError(null);
		props.onSave(preview ?? model, props.previousId);
	}

	function validateBeforeDiff() {
		setSaveAttempted(true);
		if (!preview?.provider) return false;
		if (invalidApiKey) return false;
		if (policyPatch.error) {
			setPolicyError(policyPatch.error);
			return false;
		}
		setPolicyError(null);
		return true;
	}

	return (
		<Drawer
			title={props.previousId ? tr('models.actions.editModel') : tr('models.actions.addModel')}
			onClose={props.onCancel}
			dirty={JSON.stringify(form) !== JSON.stringify(initialForm)}
			saving={props.saving}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalLLMModels'],
				value: () => preview ?? model,
				onChange: value => {
					setForm(modelFormFrom(value as LlmModel));
					merged.reset(value);
				},
				empty: makeEmptyModel()
			}}
			footer={requestClose => (
				<ConfigDiffSaveActions
					allowHybridWrite={props.databaseBacked}
					resourceDiff={{
						original: props.previousId ? modelConfigForDisplay(props.initial) : {},
						modified: modelConfigForDisplay(preview)
					}}
					diffTitle={tr('models.editor.diffTitle')}
					saveLabel={tr('models.actions.saveModel')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={validateBeforeDiff}
				/>
			)}
		>
			{fixedAndTransformed ? (
				<UnsupportedInForm supports={tr('models.editor.unsupportedFixedAndTransformed')} />
			) : null}
			<LostFieldsWarning lost={merged.lost} />
			<details className="schema-details model-help-details">
				<summary>{tr('schema.help')}</summary>
				<div className="model-help-copy">
					<p>{tr('models.help.routingSummary')}</p>
					<p>{tr('models.help.examplesHeading')}</p>
					<ul>
						<li>{renderInlineCode(tr('models.help.exampleAlias'))}</li>
						<li>{renderInlineCode(tr('models.help.exampleWildcard'))}</li>
						<li>{renderInlineCode(tr('models.help.examplePrefix'))}</li>
					</ul>
				</div>
			</details>

			<div className="form-grid">
				<Field
					label={tr('models.editor.incomingModelMatch')}
					path="name"
					tooltip={props.help.field<LlmModel>(
						'LocalLLMModels',
						'name',
						tr('models.editor.incomingModelMatchTooltip')
					)}
				>
					<Input
						value={model.name}
						onChange={event => {
							const name = event.target.value;
							update({
								model: { ...model, name },
								autoModelMatch: !name.trim() || name === defaultIncomingModelMatch(model.provider)
							});
						}}
						placeholder={model.provider ? defaultIncomingModelMatch(model.provider) : 'openai/*'}
					/>
				</Field>
				<Field
					label={tr('models.editor.displayName')}
					path="displayName"
					tooltip={props.help.field<LlmModel>(
						'LocalLLMModels',
						'displayName',
						tr('models.editor.displayNameTooltip')
					)}
				>
					<Input
						value={model.displayName ?? ''}
						onChange={event =>
							update({ model: { ...model, displayName: event.target.value || undefined } })
						}
						placeholder={tr('models.editor.displayNamePlaceholder')}
					/>
				</Field>
			</div>

			<ProviderConfigEditor
				provider={model.provider}
				params={model.params}
				auth={model.auth}
				providers={props.providers}
				help={props.help}
				apiKeyError={providerApiKeyError}
				onProviderChange={(provider, params) =>
					setForm(current => {
						const currentDefault = defaultIncomingModelMatch(current.model.provider);
						const nextDefault = defaultIncomingModelMatch(provider);
						const shouldUseDefault =
							current.autoModelMatch ||
							!current.model.name.trim() ||
							current.model.name === currentDefault;
						return {
							...current,
							autoModelMatch: current.autoModelMatch || shouldUseDefault,
							upstreamMode:
								!props.previousId && shouldUseDefault && stripPrefixCandidate(nextDefault)
									? 'strip'
									: current.upstreamMode,
							model: {
								...current.model,
								provider,
								params,
								name: shouldUseDefault ? nextDefault : current.model.name
							}
						};
					})
				}
				onParamsChange={params =>
					setForm(current => ({ ...current, model: { ...current.model, params } }))
				}
				onAuthChange={auth =>
					setForm(current => ({ ...current, model: { ...current.model, auth } }))
				}
			/>

			{providerSelected ? (
				<>
					<UpstreamModelFields
						mode={upstreamMode}
						explicitModel={explicitModel}
						customModelExpression={customModelExpression}
						gatewayModelName={model.name}
						provider={model.provider ? catalogProviderName(model.provider, props.providers) : null}
						help={props.help}
						setMode={value => update({ upstreamMode: value })}
						setExplicitModel={value => update({ explicitModel: value })}
						setCustomModelExpression={value => update({ customModelExpression: value })}
					/>

					<CollapsiblePolicySection
						icon={<SlidersHorizontal size={17} />}
						title={tr('models.editor.advanced')}
						description={tr('models.editor.advancedDescription')}
					>
						<div className="policy-editor-stack">
							<ModelMatchesEditor
								matches={model.matches ?? []}
								onChange={matches => update({ model: { ...model, matches } })}
							/>

							<ModelPoliciesInline
								model={source}
								help={props.help}
								transformation={transformation}
								finalTransformation={finalTransformation}
								health={health}
								defaultsText={defaultsText}
								overridesText={overridesText}
								requestHeaders={requestHeaders}
								responseHeaders={responseHeaders}
								promptCaching={promptCaching}
								authorization={authorization}
								setTransformation={value => update({ transformation: value })}
								setFinalTransformation={value => update({ finalTransformation: value })}
								setHealth={value => update({ health: value })}
								setDefaultsText={value => update({ defaultsText: value })}
								setOverridesText={value => update({ overridesText: value })}
								setRequestHeaders={value => update({ requestHeaders: value })}
								setResponseHeaders={value => update({ responseHeaders: value })}
								setPromptCaching={value => update({ promptCaching: value })}
								setAuthorization={value => update({ authorization: value })}
							/>
						</div>
					</CollapsiblePolicySection>
				</>
			) : null}

			{providerSelected && warnings.length ? (
				<div className="model-warning-block">
					<StatusBanner state="warn" title={tr('models.editor.warningsTitle')}>
						<ul>
							{warnings.map(warning => (
								<li key={warning}>{warning}</li>
							))}
						</ul>
					</StatusBanner>
				</div>
			) : null}
			{policyError ? (
				<StatusBanner state="bad" title={tr('models.editor.invalidPoliciesTitle')}>
					{policyError}
				</StatusBanner>
			) : null}
		</Drawer>
	);
}

type UpstreamModelMode = 'incoming' | 'explicit' | 'strip' | 'custom';

function UpstreamModelFields(props: {
	mode: UpstreamModelMode;
	explicitModel: string;
	customModelExpression: string;
	gatewayModelName: string;
	provider?: string | null;
	help: SchemaHelp;
	setMode: (mode: UpstreamModelMode) => void;
	setExplicitModel: (model: string) => void;
	setCustomModelExpression: (expression: string) => void;
}) {
	const prefix = stripPrefixCandidate(props.gatewayModelName);
	const mode = prefix || props.mode !== 'strip' ? props.mode : 'incoming';
	return (
		<>
			<FieldGroup
				label={tr('models.table.outgoingModel')}
				tooltip={props.help.field<LocalLLMParams>('LocalLLMParams', 'model')}
			>
				<SegmentedControl<UpstreamModelMode>
					ariaLabel={tr('models.table.outgoingModel')}
					value={mode}
					options={[
						{ value: 'incoming', label: tr('models.upstream.incoming') },
						{ value: 'explicit', label: tr('models.upstream.explicit') },
						...(prefix
							? [
									{
										value: 'strip' as const,
										label: tr('models.upstream.stripPrefix', { prefix: prefix.slice(0, -1) })
									}
								]
							: []),
						{ value: 'custom', label: tr('models.upstream.custom') }
					]}
					onChange={props.setMode}
				/>
			</FieldGroup>

			{mode === 'explicit' ? (
				<Field
					label={tr('models.upstream.explicitModel')}
					tooltip={props.help.field<LocalLLMParams>('LocalLLMParams', 'model')}
				>
					<CatalogModelSelector
						ariaLabel={tr('models.upstream.explicitModel')}
						value={props.explicitModel}
						provider={props.provider}
						onChange={props.setExplicitModel}
						placeholder="gpt-4.1-mini"
					/>
				</Field>
			) : null}
			{mode === 'custom' ? (
				<FieldGroup
					label={tr('models.upstream.celExpression')}
					tooltip={props.help.field<LlmModel>('LocalLLMModels', 'transformation')}
				>
					<MiniMonacoEditor
						language="cel"
						value={props.customModelExpression}
						onChange={props.setCustomModelExpression}
						placeholder='llmRequest.model.stripPrefix("anthropic/")'
					/>
				</FieldGroup>
			) : null}
		</>
	);
}

function ModelPoliciesInline(props: {
	model: LlmModel;
	help: SchemaHelp;
	transformation: Record<string, string>;
	finalTransformation: Record<string, string>;
	health: LlmModel['health'];
	defaultsText: string;
	overridesText: string;
	requestHeaders: LlmModel['requestHeaders'];
	responseHeaders: LlmModel['responseHeaders'];
	promptCaching: LlmModel['promptCaching'];
	authorization: AuthorizationDraft | null;
	setTransformation: (value: Record<string, string>) => void;
	setFinalTransformation: (value: Record<string, string>) => void;
	setHealth: (value: LlmModel['health'] | null) => void;
	setDefaultsText: (value: string) => void;
	setOverridesText: (value: string) => void;
	setRequestHeaders: (value: LlmModel['requestHeaders'] | null) => void;
	setResponseHeaders: (value: LlmModel['responseHeaders'] | null) => void;
	setPromptCaching: (value: LlmModel['promptCaching'] | null) => void;
	setAuthorization: (value: AuthorizationDraft | null) => void;
}) {
	const patch = buildModelPolicyPatch(props);
	const transformationEnabled = Object.keys(expressionMap(props.model.transformation)).length > 0;
	const finalTransformationEnabled =
		Object.keys(expressionMap(props.model.finalTransformation)).length > 0;
	const defaultsEnabled = Boolean(props.model.defaults && Object.keys(props.model.defaults).length);
	const overridesEnabled = Boolean(
		props.model.overrides && Object.keys(props.model.overrides).length
	);
	const transformationCount = Object.keys(props.transformation).length;
	const finalTransformationCount = Object.keys(props.finalTransformation).length;
	return (
		<CollapsiblePolicySection
			icon={<SlidersHorizontal size={17} />}
			title={tr('models.policies.title')}
			description={modelPolicySummary({ ...props.model, ...patch.value })}
		>
			<div className="policy-editor-stack">
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title={tr('models.policies.transformation')}
					description={
						transformationCount
							? tr('models.policies.fieldsConfigured', { count: transformationCount })
							: tr('models.policies.noFieldsConfigured')
					}
					defaultOpen={transformationEnabled}
				>
					<KeyValueEditor
						label={tr('models.policies.llmRequestFields')}
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'transformation')}
						values={props.transformation}
						keyPlaceholder={tr('models.policies.fieldNamePlaceholder')}
						valuePlaceholder={tr('models.policies.celExpressionPlaceholder')}
						valueKind="cel"
						onChange={props.setTransformation}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title={tr('models.policies.finalTransformation')}
					description={
						finalTransformationCount
							? tr('models.policies.fieldsConfigured', { count: finalTransformationCount })
							: tr('models.policies.noFieldsConfigured')
					}
					defaultOpen={finalTransformationEnabled}
				>
					<KeyValueEditor
						label={tr('models.policies.providerRequestFields')}
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'finalTransformation')}
						values={props.finalTransformation}
						keyPlaceholder={tr('models.policies.fieldNamePlaceholder')}
						valuePlaceholder={tr('models.policies.celExpressionPlaceholder')}
						valueKind="cel"
						onChange={props.setFinalTransformation}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<FileText size={17} />}
					title={tr('models.policies.defaultRequestValues')}
					description={
						props.defaultsText.trim()
							? tr('models.policies.defaultsConfigured')
							: tr('models.policies.noDefaultsConfigured')
					}
					defaultOpen={defaultsEnabled}
				>
					<YamlMappingEditor
						label={tr('models.policies.defaultsYaml')}
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'defaults')}
						value={props.defaultsText}
						onChange={props.setDefaultsText}
						placeholder="temperature: 0.2"
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<FileText size={17} />}
					title={tr('models.policies.overrideRequestValues')}
					description={
						props.overridesText.trim()
							? tr('models.policies.overridesConfigured')
							: tr('models.policies.noOverridesConfigured')
					}
					defaultOpen={overridesEnabled}
				>
					<YamlMappingEditor
						label={tr('models.policies.overridesYaml')}
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'overrides')}
						value={props.overridesText}
						onChange={props.setOverridesText}
						placeholder="stream: false"
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title={tr('models.policies.requestHeaders')}
					description={headerModifierSummary(props.requestHeaders, 'request')}
					defaultOpen={Boolean(props.model.requestHeaders)}
				>
					<HeaderModifierEditor
						value={props.requestHeaders}
						help={props.help}
						kind="request"
						onChange={props.setRequestHeaders}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title={tr('models.policies.responseHeaders')}
					description={headerModifierSummary(props.responseHeaders, 'response')}
					defaultOpen={Boolean(props.model.responseHeaders)}
				>
					<HeaderModifierEditor
						value={props.responseHeaders}
						help={props.help}
						kind="response"
						onChange={props.setResponseHeaders}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<Activity size={17} />}
					title={tr('models.policies.health')}
					description={healthSummary(props.health)}
					defaultOpen={Boolean(props.model.health)}
				>
					<HealthPolicyEditor health={props.health} help={props.help} onChange={props.setHealth} />
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<ShieldCheck size={17} />}
					title={tr('models.policies.authorization')}
					description={authorizationSummary(props.authorization)}
					defaultOpen={Boolean(props.model.authorization)}
				>
					<div className="policy-editor-stack compact">
						<AuthorizationPolicyEditor
							key={JSON.stringify(props.authorization ?? null)}
							authorization={props.authorization}
							saving={false}
							onSave={props.setAuthorization}
						/>
						{props.authorization ? (
							<Button onClick={() => props.setAuthorization(null)}>
								{tr('models.policies.clearAuthorization')}
							</Button>
						) : null}
					</div>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title={tr('models.policies.promptCaching')}
					description={promptCachingSummary(props.promptCaching)}
					defaultOpen={Boolean(props.model.promptCaching)}
				>
					<PromptCachingEditor
						value={props.promptCaching}
						help={props.help}
						onChange={props.setPromptCaching}
					/>
				</CollapsiblePolicySection>
			</div>
		</CollapsiblePolicySection>
	);
}

function buildModelPolicyPatch(args: {
	transformation: Record<string, string>;
	finalTransformation: Record<string, string>;
	health: LlmModel['health'];
	defaultsText: string;
	overridesText: string;
	requestHeaders: LlmModel['requestHeaders'];
	responseHeaders: LlmModel['responseHeaders'];
	promptCaching: LlmModel['promptCaching'];
	authorization: AuthorizationDraft | null;
}) {
	try {
		const defaults = parseOptionalYamlMapping(args.defaultsText);
		const overrides = parseOptionalYamlMapping(args.overridesText);
		const transformation = cleanEmpty(args.transformation) as
			| LlmModel['transformation']
			| undefined;
		const finalTransformation = cleanEmpty(args.finalTransformation) as
			| LlmModel['finalTransformation']
			| undefined;
		const health = cleanEmpty(args.health) as LlmModel['health'] | undefined;
		const requestHeaders = cleanEmpty(args.requestHeaders) as
			| LlmModel['requestHeaders']
			| undefined;
		const responseHeaders = cleanEmpty(args.responseHeaders) as
			| LlmModel['responseHeaders']
			| undefined;
		const promptCaching = cleanEmpty(args.promptCaching) as LlmModel['promptCaching'] | undefined;
		const authorization = cleanEmpty(args.authorization) as LlmModel['authorization'] | undefined;
		return {
			value: {
				defaults,
				overrides,
				transformation:
					transformation && Object.keys(transformation).length ? transformation : null,
				finalTransformation:
					finalTransformation && Object.keys(finalTransformation).length
						? finalTransformation
						: null,
				requestHeaders:
					requestHeaders && Object.keys(requestHeaders).length ? requestHeaders : null,
				responseHeaders:
					responseHeaders && Object.keys(responseHeaders).length ? responseHeaders : null,
				health: health && Object.keys(health).length ? health : null,
				promptCaching: promptCaching && Object.keys(promptCaching).length ? promptCaching : null,
				authorization: authorization && Object.keys(authorization).length ? authorization : null
			} satisfies Partial<LlmModel>,
			error: null
		};
	} catch (error) {
		return {
			value: {},
			error: error instanceof Error ? error.message : tr('models.policies.invalidPolicyConfig')
		};
	}
}

function modelPolicySummary(model: Partial<LlmModel>) {
	const policies = [
		model.defaults && Object.keys(model.defaults).length ? 'defaults' : null,
		model.overrides && Object.keys(model.overrides).length ? 'overrides' : null,
		model.transformation && Object.keys(model.transformation).length ? 'transformation' : null,
		model.finalTransformation && Object.keys(model.finalTransformation).length
			? 'final transformation'
			: null,
		model.requestHeaders ? 'request headers' : null,
		model.responseHeaders ? 'response headers' : null,
		model.health ? 'health' : null,
		model.authorization ? 'authorization' : null,
		model.promptCaching ? 'prompt caching' : null
	].filter(Boolean);
	return policies.length
		? tr('models.policies.configuredCount', { count: policies.length })
		: tr('models.policies.noneConfigured');
}

function VirtualModelEditor(props: {
	initial: LlmVirtualModel;
	databaseBacked: boolean;
	previousName?: string;
	baseModels: LlmModel[];
	virtualModels: LlmVirtualModel[];
	providers: LlmProvider[];
	help: SchemaHelp;
	saving: boolean;
	saveError?: string | null;
	onCancel: () => void;
	onSave: (model: LlmVirtualModel, previousName?: string) => void;
}) {
	const [model, setModel] = useState<LlmVirtualModel>(props.initial);
	const strategy: VirtualRoutingStrategy | undefined = model.routing.conditional
		? 'conditional'
		: model.routing.failover
			? 'failover'
			: model.routing.weighted
				? 'weighted'
				: undefined;
	const weightedTargets = model.routing.weighted?.targets ?? [];
	const failoverTargets = model.routing.failover?.targets ?? [];
	const conditionalTargets = model.routing.conditional?.targets ?? [];
	const targetOptions = modelTargetOptions(props.baseModels, props.providers);
	// Weighted and conditional targets may point at other virtual models; failover targets may not.
	const nestedVirtualModels = props.virtualModels
		.map(virtualModel => virtualModel.name)
		.filter(name => name !== model.name && name !== props.previousName);
	const nestedTargetOptions = [
		...targetOptions,
		...nestedVirtualModels.map(name => ({
			value: name,
			label: name,
			icon: <GitBranch size={16} />,
			searchText: `${name} ${tr('models.badge.virtual')} virtual model`
		}))
	];
	const merged = useMergedEdits(
		props.previousName ? props.initial : undefined,
		cleanEmpty(model) as LlmVirtualModel | undefined,
		['$defs', 'LocalLLMVirtualModel']
	);
	const preview = merged.value;
	const activeTargets =
		strategy === 'weighted'
			? weightedTargets
			: strategy === 'failover'
				? failoverTargets
				: conditionalTargets;
	const hasInvalidTarget = activeTargets.some(
		target =>
			!target.model.trim() ||
			((strategy === 'failover' || !nestedVirtualModels.includes(target.model)) &&
				isIncompleteWildcardTarget(target.model, props.baseModels))
	);
	const hasInvalidConditionalFallback =
		strategy === 'conditional' &&
		conditionalTargets.some(
			(target, index) => !target.when?.trim() && index !== conditionalTargets.length - 1
		);
	const failoverGroups = failoverTargetGroups(failoverTargets);
	const weightedRows = useRowKeys(weightedTargets.length);
	const failoverRows = useRowKeys(failoverGroups.length);
	const conditionalRows = useRowKeys(conditionalTargets.length);
	const defaultTarget = defaultVirtualTargetModel(props.baseModels);
	const saveDisabled =
		props.saving ||
		(strategy !== undefined &&
			(activeTargets.length === 0 || hasInvalidTarget || hasInvalidConditionalFallback));
	const [initialDraft] = useState(() => JSON.stringify(model));

	function setStrategy(next: VirtualRoutingStrategy) {
		if (next === 'weighted') {
			setModel(current => ({
				...current,
				routing: {
					weighted: {
						targets: current.routing.weighted?.targets?.length
							? current.routing.weighted.targets
							: [{ model: defaultTarget, weight: 1 }]
					}
				}
			}));
			return;
		}
		if (next === 'conditional') {
			setModel(current => ({
				...current,
				routing: {
					conditional: {
						targets: current.routing.conditional?.targets?.length
							? current.routing.conditional.targets
							: [
									{
										when: 'json(request.body).route == "default"',
										model: defaultTarget
									},
									{ model: defaultTarget }
								]
					}
				}
			}));
			return;
		}
		setModel(current => ({
			...current,
			routing: {
				failover: {
					targets: current.routing.failover?.targets?.length
						? current.routing.failover.targets
						: [{ model: defaultTarget, priority: 0 }]
				}
			}
		}));
	}

	function updateWeighted(
		index: number,
		patch: Partial<NonNullable<LlmVirtualModel['routing']['weighted']>['targets'][number]>
	) {
		setModel(current => {
			const targets = [...(current.routing.weighted?.targets ?? [])];
			targets[index] = { ...targets[index], ...patch };
			return { ...current, routing: { weighted: { targets } } };
		});
	}

	function updateFailoverGroups(groups: FailoverVirtualTarget[][]) {
		setModel(current => ({
			...current,
			routing: {
				failover: {
					targets: groups.flatMap((group, priority) =>
						group.map(target => ({ ...target, priority }))
					)
				}
			}
		}));
	}

	function updateConditional(index: number, patch: Partial<ConditionalVirtualTarget>) {
		setModel(current => {
			const targets = [...(current.routing.conditional?.targets ?? [])];
			targets[index] = cleanEmpty({
				...targets[index],
				...patch
			}) as ConditionalVirtualTarget;
			return { ...current, routing: { conditional: { targets } } };
		});
	}

	return (
		<Drawer
			title={
				props.previousName
					? tr('models.actions.editVirtualModel')
					: tr('models.actions.addVirtualModel')
			}
			onClose={props.onCancel}
			dirty={JSON.stringify(model) !== initialDraft}
			saving={props.saving}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalLLMVirtualModel'],
				value: () => preview ?? model,
				onChange: value => {
					setModel(value as LlmVirtualModel);
					merged.reset(value);
				},
				empty: makeEmptyVirtualModel(defaultTarget)
			}}
			footer={requestClose => (
				<ConfigDiffSaveActions
					allowHybridWrite={props.databaseBacked}
					resourceDiff={{
						original: props.previousName ? props.initial : {},
						modified: preview ?? {}
					}}
					diffTitle={tr('models.virtual.diffTitle')}
					saveLabel={tr('models.actions.saveVirtualModel')}
					saving={props.saving}
					saveDisabled={saveDisabled}
					onCancel={requestClose}
					onSave={() => props.onSave(preview ?? model, props.previousName)}
				/>
			)}
		>
			{strategy ? null : <UnsupportedInForm supports={tr('models.virtual.unsupportedRouting')} />}
			<LostFieldsWarning lost={merged.lost} />
			<Field
				label={tr('models.virtual.name')}
				path="name"
				tooltip={props.help.field<LlmVirtualModel>('LocalLLMVirtualModel', 'name')}
			>
				<Input
					value={model.name}
					onChange={event => setModel({ ...model, name: event.target.value })}
					placeholder="resilient"
				/>
			</Field>

			<FieldGroup
				label={tr('models.virtual.routingStrategy')}
				tooltip={props.help.field<LlmVirtualModel>('LocalLLMVirtualModel', 'routing')}
			>
				<SegmentedControl<VirtualRoutingStrategy | ''>
					ariaLabel={tr('models.virtual.routingStrategy')}
					value={strategy ?? ''}
					options={[
						{ value: 'weighted', label: tr('models.virtual.strategyOption.weighted') },
						{ value: 'failover', label: tr('models.virtual.strategyOption.failover') },
						{ value: 'conditional', label: tr('models.virtual.strategyOption.conditional') }
					]}
					onChange={next => next && setStrategy(next)}
				/>
			</FieldGroup>

			{strategy === 'weighted' ? (
				<FieldGroup
					label={tr('models.virtual.weightedTargets')}
					tooltip={props.help.field<LocalLLMWeightedRouting>('LocalLLMWeightedRouting', 'targets')}
				>
					<div className="target-list">
						{weightedTargets.map((target, index) => (
							<div className="target-row weighted" key={weightedRows.keys[index]}>
								<VirtualTargetSelector
									label={tr('models.virtual.model')}
									targetModel={target.model}
									baseModels={props.baseModels}
									virtualModels={nestedVirtualModels}
									options={nestedTargetOptions}
									providers={props.providers}
									onChange={value => updateWeighted(index, { model: value })}
								/>
								<div className="target-field">
									<span className="target-label">{tr('models.virtual.weight')}</span>
									<InputNumber
										aria-label={tr('models.virtual.weight')}
										value={target.weight ?? 1}
										onChange={weight => updateWeighted(index, { weight: weight || 1 })}
										min={1}
									/>
								</div>
								<Button
									danger
									aria-label={tr('models.virtual.removeTarget')}
									onClick={() => {
										weightedRows.remove(index);
										setModel(current => ({
											...current,
											routing: {
												weighted: {
													targets: (current.routing.weighted?.targets ?? []).filter(
														(_, itemIndex) => itemIndex !== index
													)
												}
											}
										}));
									}}
									icon={<Trash2 size={16} />}
								/>
							</div>
						))}
					</div>
					<Button
						icon={<Plus size={16} />}
						onClick={() =>
							setModel(current => ({
								...current,
								routing: {
									weighted: {
										targets: [
											...(current.routing.weighted?.targets ?? []),
											{ model: defaultTarget, weight: 1 }
										]
									}
								}
							}))
						}
					>
						{tr('models.virtual.addTarget')}
					</Button>
				</FieldGroup>
			) : strategy === 'failover' ? (
				<FieldGroup
					label={tr('models.virtual.failoverTargets')}
					tooltip={props.help.field<LocalLLMFailoverRouting>('LocalLLMFailoverRouting', 'targets')}
				>
					<div className="failover-group-list">
						{failoverGroups.map((group, groupIndex) => (
							<FailoverGroupCard
								key={failoverRows.keys[groupIndex]}
								group={group}
								groupIndex={groupIndex}
								baseModels={props.baseModels}
								options={targetOptions}
								providers={props.providers}
								defaultTarget={defaultTarget}
								onChange={next =>
									updateFailoverGroups(
										failoverGroups.map((item, itemIndex) =>
											itemIndex === groupIndex ? next : item
										)
									)
								}
								onRemove={() => {
									failoverRows.remove(groupIndex);
									updateFailoverGroups(
										failoverGroups.filter((_, itemIndex) => itemIndex !== groupIndex)
									);
								}}
							/>
						))}
					</div>
					<Button
						icon={<Plus size={16} />}
						onClick={() =>
							updateFailoverGroups([
								...failoverGroups,
								[{ model: defaultTarget, priority: failoverGroups.length }]
							])
						}
					>
						{tr('models.virtual.addFallbackGroup')}
					</Button>
				</FieldGroup>
			) : (
				<FieldGroup
					label={tr('models.virtual.conditionalTargets')}
					tooltip={props.help.field<LocalLLMConditionalRouting>(
						'LocalLLMConditionalRouting',
						'targets'
					)}
				>
					<div className="target-list">
						{conditionalTargets.map((target, index) => {
							const isFallback = !target.when?.trim();
							return (
								<div className="conditional-target-card" key={conditionalRows.keys[index]}>
									<div className="match-card-header">
										<strong>
											{isFallback
												? tr('models.virtual.fallback')
												: tr('models.virtual.ruleNumber', { index: index + 1 })}
										</strong>
										<Tooltip content={tr('models.virtual.removeRule')}>
											<Button
												danger
												aria-label={tr('models.virtual.removeConditionalTarget')}
												onClick={() => {
													conditionalRows.remove(index);
													setModel(current => ({
														...current,
														routing: {
															conditional: {
																targets: (current.routing.conditional?.targets ?? []).filter(
																	(_, itemIndex) => itemIndex !== index
																)
															}
														}
													}));
												}}
												icon={<Trash2 size={15} />}
											/>
										</Tooltip>
									</div>
									<div className="conditional-target-body">
										<FieldGroup
											label={tr('models.virtual.condition')}
											tooltip={props.help.field<LocalLLMConditionalTarget>(
												'LocalLLMConditionalTarget',
												'when'
											)}
										>
											<MiniMonacoEditor
												language="cel"
												value={target.when ?? ''}
												onChange={value =>
													updateConditional(index, {
														when: value.trim() ? value : undefined
													})
												}
												placeholder={
													index === conditionalTargets.length - 1
														? tr('models.virtual.blankFinalConditionPlaceholder')
														: 'json(request.body).route == "code"'
												}
											/>
										</FieldGroup>
										<VirtualTargetSelector
											label={tr('models.virtual.targetModel')}
											targetModel={target.model}
											baseModels={props.baseModels}
											virtualModels={nestedVirtualModels}
											options={nestedTargetOptions}
											providers={props.providers}
											onChange={value => updateConditional(index, { model: value })}
										/>
									</div>
								</div>
							);
						})}
					</div>
					{hasInvalidConditionalFallback ? (
						<StatusBanner state="warn" title={tr('models.virtual.onlyFinalCanOmitCondition')} />
					) : null}
					<div className="button-row">
						<Button
							icon={<Plus size={16} />}
							onClick={() =>
								setModel(current => ({
									...current,
									routing: {
										conditional: {
											targets: [
												...(current.routing.conditional?.targets ?? []),
												{
													when: 'json(request.body).route == "code"',
													model: defaultTarget
												}
											]
										}
									}
								}))
							}
						>
							{tr('models.virtual.addRule')}
						</Button>
						<Button
							icon={<Plus size={16} />}
							onClick={() => {
								for (let index = conditionalTargets.length - 1; index >= 0; index--) {
									if (!conditionalTargets[index].when?.trim()) conditionalRows.remove(index);
								}
								setModel(current => ({
									...current,
									routing: {
										conditional: {
											targets: [
												...(current.routing.conditional?.targets ?? []).filter(target =>
													target.when?.trim()
												),
												{ model: defaultTarget }
											]
										}
									}
								}));
							}}
						>
							{tr('models.virtual.addFallback')}
						</Button>
					</div>
				</FieldGroup>
			)}
		</Drawer>
	);
}

function FailoverGroupCard(props: {
	group: FailoverVirtualTarget[];
	groupIndex: number;
	baseModels: LlmModel[];
	options: ReturnType<typeof modelTargetOptions>;
	providers: LlmProvider[];
	defaultTarget: string;
	onChange: (group: FailoverVirtualTarget[]) => void;
	onRemove: () => void;
}) {
	const rows = useRowKeys(props.group.length);
	return (
		<section className="match-card">
			<div className="match-card-header">
				<strong>
					{props.groupIndex === 0
						? tr('models.virtual.firstAttempt')
						: tr('models.virtual.fallbackGroupNumber', { index: props.groupIndex + 1 })}
				</strong>
				<Tooltip content={tr('models.virtual.removeGroup')}>
					<Button
						danger
						aria-label={tr('models.virtual.removeFailoverGroupAria', {
							index: props.groupIndex + 1
						})}
						onClick={props.onRemove}
						icon={<Trash2 size={15} />}
					/>
				</Tooltip>
			</div>
			<div className="match-card-body">
				<div className="target-list">
					{props.group.map((target, targetIndex) => (
						<div className="target-row failover" key={rows.keys[targetIndex]}>
							<VirtualTargetSelector
								label={tr('models.virtual.model')}
								targetModel={target.model}
								baseModels={props.baseModels}
								options={props.options}
								providers={props.providers}
								onChange={value =>
									props.onChange(
										props.group.map((groupTarget, groupTargetIndex) =>
											groupTargetIndex === targetIndex
												? { ...groupTarget, model: value }
												: groupTarget
										)
									)
								}
							/>
							<Button
								danger
								aria-label={tr('models.virtual.removeTarget')}
								onClick={() => {
									// A group without targets is removed.
									if (props.group.length === 1) {
										props.onRemove();
										return;
									}
									rows.remove(targetIndex);
									props.onChange(
										props.group.filter((_, groupTargetIndex) => groupTargetIndex !== targetIndex)
									);
								}}
								icon={<Trash2 size={16} />}
							/>
						</div>
					))}
				</div>
				<Button
					size="small"
					icon={<Plus size={16} />}
					onClick={() =>
						props.onChange([
							...props.group,
							{ model: props.defaultTarget, priority: props.groupIndex }
						])
					}
				>
					{tr('models.virtual.addTarget')}
				</Button>
			</div>
		</section>
	);
}

function VirtualTargetSelector(props: {
	label: string;
	targetModel: string;
	baseModels: LlmModel[];
	virtualModels?: string[];
	options: Array<{
		value: string;
		label: ReactNode;
		icon?: ReactNode;
		searchText?: string;
	}>;
	providers: LlmProvider[];
	onChange: (model: string) => void;
}) {
	const isVirtualTarget = props.virtualModels?.includes(props.targetModel) ?? false;
	const selectedModelName = isVirtualTarget
		? props.targetModel
		: selectedConfiguredModelName(props.targetModel, props.baseModels);
	const selectedModel = isVirtualTarget
		? undefined
		: props.baseModels.find(model => model.name === selectedModelName);
	const provider = selectedModel
		? catalogProviderName(selectedModel.provider, props.providers)
		: null;

	return (
		<div className="target-field">
			<span className="target-label">{props.label}</span>
			<Dropdown
				ariaLabel={props.label}
				value={selectedModelName}
				searchable
				options={props.options}
				placeholder={tr('models.virtual.noConfiguredModels')}
				onChange={value => props.onChange(concreteModelName(value, ''))}
			/>
			{selectedModel && isWildcardModelName(selectedModel.name) ? (
				<WildcardModelSelector
					ariaLabel={tr('models.virtual.specificModel')}
					model={selectedModel}
					value={props.targetModel}
					provider={provider}
					onChange={props.onChange}
					placeholder="claude-haiku-4-5"
				/>
			) : null}
		</div>
	);
}

function ProviderBadge(props: { provider: ProviderName }) {
	return (
		<Tag className="provider-badge" icon={<ProviderIcon provider={props.provider} />}>
			{providerDisplayName(props.provider)}
		</Tag>
	);
}

function ModelProviderBadge(props: { model: LlmModel; providers: LlmProvider[] }) {
	const reference = providerReferenceName(props.model.provider);
	if (reference) {
		const shared = props.providers.find(provider => provider.name === reference);
		const provider = shared ? providerLabel(shared.provider) : 'custom';
		return (
			<TagLink
				className="provider-badge badge-link"
				icon={<ProviderIcon provider={provider as ProviderName} />}
				to="/llm/providers"
				search={{ provider: reference }}
			>
				{reference} <span className="muted">{tr('models.badge.reference')}</span>
			</TagLink>
		);
	}
	return <ProviderBadge provider={providerLabel(props.model.provider) as ProviderName} />;
}

function ModelPolicyState(props: { model: LlmModel; warnings: number }) {
	const policies = [
		props.model.defaults && Object.keys(props.model.defaults).length ? 'defaults' : null,
		props.model.overrides && Object.keys(props.model.overrides).length ? 'overrides' : null,
		props.model.transformation && Object.keys(props.model.transformation).length
			? 'transformation'
			: null,
		props.model.finalTransformation && Object.keys(props.model.finalTransformation).length
			? 'finalTransformation'
			: null,
		props.model.requestHeaders ? 'requestHeaders' : null,
		props.model.responseHeaders ? 'responseHeaders' : null,
		props.model.health ? 'health' : null,
		props.model.authorization ? 'authorization' : null,
		props.model.promptCaching ? 'promptCaching' : null
	].filter(Boolean);
	if (props.warnings > 0)
		return (
			<Tag color="warning">{tr('models.policyState.warningCount', { count: props.warnings })}</Tag>
		);
	if (props.model.auth) return <Tag>{tr('models.policyState.customAuthDetected')}</Tag>;
	if (policies.length > 0)
		return (
			<Tag color="success">{tr('models.policyState.policyCount', { count: policies.length })}</Tag>
		);
	return <Tag>{tr('models.policyState.none')}</Tag>;
}

function parseOptionalYamlMapping(text: string) {
	const trimmed = text.trim();
	if (!trimmed || trimmed === '{}') return null;
	const parsed = parseYamlText(trimmed);
	if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
		throw new Error(tr('models.validation.expectedYamlMapping'));
	}
	return parsed as Record<string, unknown>;
}

function optionalMappingYamlText(value: Record<string, unknown> | null | undefined) {
	return value && Object.keys(value).length ? toYamlText(value) : '';
}

function modelConfigForDisplay(model: LlmModel | undefined) {
	if (!model) return {};
	const { id: _id, ...config } = model;
	return config;
}

function initialUpstreamMode(model: LlmModel): UpstreamModelMode {
	if (model.params?.model) return 'explicit';
	const expression = model.transformation?.model;
	if (expression && expression === stripPrefixExpression(stripPrefixCandidate(model.name)))
		return 'strip';
	if (expression) return 'custom';
	return 'incoming';
}

function stripPrefixCandidate(name: string) {
	const slash = name.indexOf('/');
	if (slash < 0) return null;
	return name.slice(0, slash + 1);
}

function stripPrefixExpression(prefix: string | null) {
	if (!prefix) return null;
	return `llmRequest.model.stripPrefix("${prefix}")`;
}

function defaultIncomingModelMatch(provider: LlmModel['provider']) {
	const providerName = providerReferenceName(provider) ?? providerLabel(provider);
	return `${providerName === 'openAI' ? 'openai' : providerName || 'model'}/*`;
}

function applyUpstreamMode(
	model: LlmModel,
	mode: UpstreamModelMode,
	explicitModel: string,
	customModelExpression: string
): LlmModel {
	const next: LlmModel = structuredClone(model);
	next.name = next.name.trim();
	explicitModel = explicitModel.trim();
	const transformation = { ...(next.transformation ?? {}) };
	delete transformation.model;
	const prefixExpression = stripPrefixExpression(stripPrefixCandidate(next.name));

	if (mode === 'strip' && prefixExpression) {
		transformation.model = prefixExpression;
	} else if (mode === 'custom' && customModelExpression.trim()) {
		transformation.model = customModelExpression.trim();
	}

	next.transformation = Object.keys(transformation).length ? transformation : null;

	if (providerReferenceName(next.provider)) {
		next.params = mode === 'explicit' && explicitModel ? { model: explicitModel } : undefined;
		return next;
	}
	next.params = { ...(next.params ?? {}) };

	if (mode === 'explicit') {
		next.params.model = explicitModel || null;
	} else {
		next.params.model = null;
	}

	return next;
}

function expressionMap(value: LlmModel['transformation']): Record<string, string> {
	if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
	return Object.fromEntries(
		Object.entries(value).filter((entry): entry is [string, string] => typeof entry[1] === 'string')
	);
}

function authorizationSummary(value: AuthorizationDraft | null | undefined) {
	const rules = Array.isArray(value?.rules) ? value.rules : [];
	if (!rules.length) return tr('models.policies.noAuthorizationRules');
	return tr('models.policies.authorizationRulesConfigured', { count: rules.length });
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

function renderInlineCode(text: string): ReactNode {
	const counts = new Map<string, number>();
	return text
		.split(/(`[^`]+`)/g)
		.filter(Boolean)
		.map(part => {
			if (!part.startsWith('`') || !part.endsWith('`')) return part;
			const occurrence = (counts.get(part) ?? 0) + 1;
			counts.set(part, occurrence);
			return <code key={`${part}#${occurrence}`}>{part.slice(1, -1)}</code>;
		});
}
