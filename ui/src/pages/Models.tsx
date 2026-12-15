import { createLink } from '@tanstack/react-router';
import { Button, Input, InputNumber, Table, Tag } from 'antd';
import {
	Activity,
	Check,
	CornerDownRight,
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
import { FlowBanner, NextSteps } from '@/components/NextSteps';
import {
	ButtonLink,
	ConfirmDialog,
	Drawer,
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
import { modelLabel, modelOptionValue, modelSubtitle } from '@/modelLabel';
import { catalogProviderName, isWildcardModelName } from '@/modelResolution';
import { outgoingModel } from '@/outgoingModel';
import { DumpModelsView } from '@/pages/models/DumpModelsView';
import { ModelActivity, useModelActivity } from '@/pages/models/ModelActivity';
import { ModelMatchesEditor, normalizeMatches } from '@/pages/models/ModelMatchesEditor';
import {
	HeaderModifierEditor,
	headerModifierSummary,
	healthSummary,
	PromptCachingEditor,
	promptCachingSummary,
	YamlMappingEditor
} from '@/pages/models/ModelPolicyEditors';
import { ModelRoutingPreview, type RoutingUpstream } from '@/pages/models/ModelRoutingPreview';
import { ModelTargetCombobox } from '@/pages/models/ModelTargetCombobox';
import {
	clearModelSearch,
	type ModelHash,
	modelFromProviderReference,
	modelHashFromUrl,
	providerFromUrl,
	setModelHash
} from '@/pages/models/modelRouteState';
import { isPassthroughAuth, ProviderConfigEditor } from '@/pages/models/ProviderConfigEditor';
import {
	defaultVirtualTargetModel,
	failoverTargetGroups,
	isIncompleteWildcardTarget,
	virtualModelStrategy,
	virtualModelSummary
} from '@/pages/models/virtualModelUtils';
import { ReadonlyModeBanner } from '@/pages/traffic/TrafficConfigDumpPanel';
import { AuthorizationPolicyEditor } from '@/policies/AuthorizationPolicyEditor';
import { awsCredentialSummary } from '@/policies/backendAuth/awsAssumeRole';
import { HealthFields } from '@/policies/HealthPolicyEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord, parseYamlText, toYamlText } from '@/policies/policyUtils';
import type { AuthorizationDraft } from '@/policies/types';
import { canonicalProviderName } from '@/providerName';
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
				<PageHeader
					title="LLM Models"
					description="Configure the models callers can request and the providers that serve them."
				/>
				<Panel>
					<StatusBanner state="loading" title="Detecting model configuration mode" />
				</Panel>
			</div>
		);
	}
	if (mode.data?.mode === 'dump') {
		return (
			<div className="page-stack">
				<PageHeader
					title="LLM Models"
					description="Read-only model inventory from the active gateway dump."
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
	// Closing the editor resets the save, so a new model is tracked here.
	const [created, setCreated] = useState(false);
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
	const activityModels = useMemo(() => [...models, ...virtualModels], [models, virtualModels]);
	const activity = useModelActivity(activityModels);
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
			setCreated(false);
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
	const saveError = upsertResource.error?.message ?? deleteResource.error?.message ?? null;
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
		setCreated(false);
		resetFinishedSaves(upsertResource, deleteResource);
	}

	function saveModel(model: LlmModel, previousId?: string) {
		if (hybrid) model.id ??= randomUuid();
		upsertResource.mutate(
			{ kind: 'llm.model', value: model, previousId, row: editingRow },
			{
				onSuccess: () => {
					closeModelEditor();
					setCreated(!previousId);
				}
			}
		);
	}

	function deleteModel(id: string) {
		setCreated(false);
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
			{
				onSuccess: () => {
					closeVirtualModelEditor();
					setCreated(!previousName);
				}
			}
		);
	}

	function deleteVirtualModel(name: string) {
		setCreated(false);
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
				title="LLM Models"
				description="Configure the models callers can request and the providers that serve them."
				actions={
					<div className="button-row">
						<Button icon={<GitBranch size={16} />} onClick={openNewVirtualModel}>
							Add virtual model
						</Button>
						<Button type="primary" icon={<Plus size={16} />} onClick={openNewModel}>
							Add model
						</Button>
					</div>
				}
			/>

			{saveError && !activeEditing && !activeVirtualEditing ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}
			{created ? (
				<NextSteps
					title="Model added"
					steps={['playground', 'keys', 'clientSetup']}
					docs="documentation/llm/about/"
				/>
			) : (
				<FlowBanner saved={saved ? 'Configuration saved' : undefined} />
			)}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title="Loading models" />
				) : error ? (
					<StatusBanner state="bad" title="Configuration API unavailable">
						{error.message}
					</StatusBanner>
				) : modelQuery.forbidden && virtualModelQuery.forbidden ? (
					<EmptyState
						title="Models are hidden"
						description="Your access does not include viewing models."
					/>
				) : modelRows.length === 0 ? (
					<EmptyState
						title="No models configured"
						description="Create the first model to make LLM traffic available through the gateway."
						action={
							<div className="button-row">
								<Button type="primary" icon={<Plus size={16} />} onClick={openNewModel}>
									Add model
								</Button>
								<Button icon={<GitBranch size={16} />} onClick={openNewVirtualModel}>
									Add virtual model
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
									title: 'Name',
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
												title: 'Source',
												key: 'source',
												render: (_: unknown, row: ModelRow) => (
													<Tag>{row.source === 'database' ? 'Database' : 'File'}</Tag>
												)
											}
										]
									: []),
								{
									title: 'Provider',
									key: 'provider',
									render: (_, row) =>
										row.kind === 'virtual' ? (
											<Tag className="provider-badge" icon={<GitBranch size={14} />}>
												Virtual
											</Tag>
										) : (
											<ModelProviderBadge model={row.model} providers={providers} />
										)
								},
								{
									title: 'Outgoing model',
									key: 'outgoing',
									render: (_, row) =>
										row.kind === 'virtual' ? (
											virtualModelSummary(row.model)
										) : (
											<OutgoingModel model={row.model} providers={providers} />
										)
								},
								{
									title: 'Policy state',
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
								...(activity
									? [
											{
												title: 'Last 24h',
												key: 'activity',
												render: (_: unknown, row: ModelRow) => (
													<ModelActivity
														name={row.model.name}
														data={activity.get(row.model.name)}
													/>
												)
											}
										]
									: []),
								{
									key: 'actions',
									align: 'right',
									onHeaderCell: () => ({ 'aria-label': 'Actions' }),
									render: (_, row) => {
										const fileOwned = hybrid && row.source === 'file';
										return (
											<div className="row-actions">
												<Tooltip content="Open in playground">
													<ButtonLink
														color="default"
														variant="outlined"
														aria-label="Open in playground"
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
												<Tooltip content="Edit model">
													<Button
														aria-label="Edit model"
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
														fileOwned ? 'File-owned models cannot be deleted here' : 'Delete model'
													}
												>
													<Button
														danger
														aria-label="Delete model"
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
					otherModels={models.filter(model => modelIdentity(model) !== activeEditing.previousId)}
					takenNames={[
						...models
							.filter(model => modelIdentity(model) !== activeEditing.previousId)
							.map(model => model.name),
						...virtualModels.map(model => model.name)
					]}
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
					title={`Delete ${deleting.kind}?`}
					destructive
					confirmLabel={`Delete ${deleting.kind}`}
					confirmDisabled={saving}
					onCancel={() => setDeleting(null)}
					onConfirm={() =>
						deleting.kind === 'virtual model'
							? deleteVirtualModel(deleting.id)
							: deleteModel(deleting.id)
					}
				>
					<p>
						Delete <strong>{deleting.name}</strong>? This cannot be undone.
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
	const exposeMode = initialExposeMode(model, initialUpstreamMode(model));
	const upstreamMode = exposeMode === 'all' ? 'strip' : initialUpstreamMode(model);
	return {
		// The model itself, for which policy sections start open.
		source: model,
		model:
			model.name || !model.provider
				? model
				: { ...model, name: defaultIncomingModelMatch(model.provider) },
		autoModelMatch: !model.name,
		exposeMode,
		upstreamMode,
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
	otherModels: LlmModel[];
	// Names of the other models and virtual models, which this one cannot reuse.
	takenNames: string[];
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
		exposeMode,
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
	// A new model is set up in steps; an existing one is edited in a single form.
	const wizard = !props.previousId;
	const [step, setStep] = useState<ModelStepNumber>(() =>
		providerReferenceName(props.initial.provider) ? 3 : props.initial.provider ? 2 : 1
	);
	const [reached, setReached] = useState<ModelStepNumber>(step);
	const warnings = modelWarnings(model);
	const incompleteClientCredentials = incompleteOAuthClientCredentials(model.auth);
	const missingWorkspace =
		canonicalProviderName(providerLabel(model.provider)) === 'databricks' &&
		!model.params?.databricksWorkspace?.trim();
	const invalidApiKey = invalidProviderApiKey(model.params?.apiKey) || incompleteClientCredentials;
	const invalidConnection = invalidApiKey || missingWorkspace;
	const nameTaken =
		model.name.trim() !== (props.previousId ? props.initial.name : undefined) &&
		props.takenNames.includes(model.name.trim());
	const providerApiKeyError = !saveAttempted
		? null
		: incompleteClientCredentials
			? 'Enter a client ID and client secret.'
			: invalidApiKey
				? 'Enter an API key, or choose No API key.'
				: null;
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

	function setExposeMode(next: ExposeMode) {
		if (next === 'all') {
			update({
				exposeMode: next,
				autoModelMatch: true,
				upstreamMode: 'strip',
				model: { ...model, name: defaultIncomingModelMatch(model.provider) }
			});
		} else if (next === 'single') {
			update({
				exposeMode: next,
				autoModelMatch: false,
				upstreamMode: 'incoming',
				model: { ...model, name: isWildcardModelName(model.name) ? '' : model.name }
			});
		} else {
			update({ exposeMode: next });
		}
	}

	function openStep(next: ModelStepNumber) {
		setStep(next);
		setReached(current => (next > current ? next : current));
	}

	function continueToModels() {
		setSaveAttempted(true);
		if (invalidConnection) return;
		setSaveAttempted(false);
		openStep(3);
	}

	// The section holding a field that blocks saving.
	function blockingStep(): ModelStepNumber | null {
		if (!preview?.provider) return 1;
		if (invalidConnection) return 2;
		if (nameTaken || !model.name.trim()) return 3;
		return null;
	}

	function save() {
		setSaveAttempted(true);
		const blocking = blockingStep();
		if (blocking) {
			if (wizard) openStep(blocking);
			return;
		}
		if (policyPatch.error) {
			setPolicyError(policyPatch.error);
			return;
		}
		setPolicyError(null);
		props.onSave(preview ?? model, props.previousId);
	}

	function validateBeforeDiff() {
		setSaveAttempted(true);
		const blocking = blockingStep();
		if (blocking) {
			if (wizard) openStep(blocking);
			return false;
		}
		if (policyPatch.error) {
			setPolicyError(policyPatch.error);
			return false;
		}
		setPolicyError(null);
		return true;
	}

	function providerEditor(section?: 'provider' | 'credentials') {
		return (
			<ProviderConfigEditor
				section={section}
				provider={model.provider}
				params={model.params}
				auth={model.auth}
				providers={props.providers}
				help={props.help}
				apiKeyError={providerApiKeyError}
				workspaceError={saveAttempted && missingWorkspace ? 'Enter a Databricks workspace.' : null}
				onProviderChange={(provider, params) => {
					if (step === 1) setReached(1);
					setForm(current => {
						const currentDefault = defaultIncomingModelMatch(current.model.provider);
						const nextDefault = defaultIncomingModelMatch(provider);
						const all = current.exposeMode === 'all';
						const shouldUseDefault =
							all ||
							current.autoModelMatch ||
							!current.model.name.trim() ||
							current.model.name === currentDefault;
						return {
							...current,
							autoModelMatch: current.autoModelMatch || shouldUseDefault,
							upstreamMode:
								all || (!props.previousId && shouldUseDefault && stripPrefixCandidate(nextDefault))
									? 'strip'
									: current.upstreamMode,
							model: {
								...current.model,
								provider,
								params,
								name: shouldUseDefault ? nextDefault : current.model.name
							}
						};
					});
				}}
				onParamsChange={params =>
					setForm(current => ({ ...current, model: { ...current.model, params } }))
				}
				onAuthChange={auth =>
					setForm(current => ({ ...current, model: { ...current.model, auth } }))
				}
			/>
		);
	}

	const catalogProvider = model.provider
		? catalogProviderName(model.provider, props.providers)
		: null;
	const routed = preview?.name ? preview : model;
	const routingPreview = (
		<ModelRoutingPreview
			match={routed.name}
			upstream={routingUpstream(routed, props.providers)}
			provider={catalogProvider}
			configuredModels={props.otherModels
				.filter(
					other =>
						!isWildcardModelName(other.name) &&
						JSON.stringify(other.provider) === JSON.stringify(model.provider)
				)
				.map(other => other.name)}
			onCustomize={exposeMode === 'custom' ? undefined : () => setExposeMode('custom')}
		/>
	);

	const modelFields = (
		<>
			{nameTaken ? (
				<div className="model-warning-block">
					<StatusBanner state="bad" title={`A model named ${model.name.trim()} already exists`}>
						Edit that model instead, or choose One model or Custom to use a different name.
					</StatusBanner>
				</div>
			) : null}
			<FieldGroup label="Models" tooltip="Which models clients can request through this entry.">
				<SegmentedControl<ExposeMode>
					ariaLabel="Models"
					value={exposeMode}
					options={[
						{ value: 'all', label: 'All models' },
						{ value: 'single', label: 'One model' },
						{ value: 'custom', label: 'Custom' }
					]}
					onChange={setExposeMode}
				/>
			</FieldGroup>
			{exposeMode === 'all' ? routingPreview : null}
			{exposeMode === 'single' ? (
				<Field
					label="Model name"
					path="name"
					tooltip="The provider's model name. Clients request it by this name."
				>
					<CatalogModelSelector
						ariaLabel="Model name"
						value={model.name}
						provider={catalogProvider}
						onChange={name => update({ model: { ...model, name } })}
					/>
				</Field>
			) : null}
			{exposeMode === 'single' ? routingPreview : null}
			{exposeMode === 'custom' ? (
				<>
					<details className="schema-details model-help-details">
						<summary>Help</summary>
						<div className="model-help-copy">
							<p>
								Agentgateway routes requests by matching an incoming model name, and then sending it
								to the configured model. The outgoing model can be passed through from the incoming
								model, be transformed, or be a static model.
							</p>
							<p>Some examples:</p>
							<ul>
								<li>
									Match <code>fast</code> and send to <code>gpt-mini</code>.
								</li>
								<li>
									Match <code>*</code> and forward the model as-is.
								</li>
								<li>
									Match <code>openai/*</code> and strip the <code>openai/</code> prefix, forwarding
									the remaining model as-is.
								</li>
							</ul>
						</div>
					</details>

					<div className="form-grid">
						<Field
							label="Incoming model match"
							path="name"
							tooltip={props.help.field<LlmModel>(
								'LocalLLMModels',
								'name',
								'The model name matched from incoming requests. Use an exact name like gpt-4.1-mini or a wildcard like openai/*.'
							)}
						>
							<Input
								value={model.name}
								onChange={event => {
									const name = event.target.value;
									update({
										model: { ...model, name },
										autoModelMatch:
											!name.trim() || name === defaultIncomingModelMatch(model.provider)
									});
								}}
								placeholder={
									model.provider ? defaultIncomingModelMatch(model.provider) : 'openai/*'
								}
							/>
						</Field>
						<Field
							label="Display name"
							path="displayName"
							tooltip={props.help.field<LlmModel>(
								'LocalLLMModels',
								'displayName',
								'Optional label for lists and pickers. Matching still uses the incoming model match.'
							)}
						>
							<Input
								value={model.displayName ?? ''}
								onChange={event =>
									update({ model: { ...model, displayName: event.target.value || undefined } })
								}
								placeholder="Defaults to the model match"
							/>
						</Field>
					</div>
					<UpstreamModelFields
						mode={upstreamMode}
						explicitModel={explicitModel}
						customModelExpression={customModelExpression}
						gatewayModelName={model.name}
						provider={catalogProvider}
						help={props.help}
						setMode={value => update({ upstreamMode: value })}
						setExplicitModel={value => update({ explicitModel: value })}
						setCustomModelExpression={value => update({ customModelExpression: value })}
					/>
					{routingPreview}
				</>
			) : null}
		</>
	);

	return (
		<Drawer
			title={props.previousId ? 'Edit model' : 'Add model'}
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
					openStep(3);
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
					diffTitle="Model resource diff"
					saveLabel="Save model"
					saveDisabled={wizard && reached < 3}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={validateBeforeDiff}
				/>
			)}
		>
			{fixedAndTransformed ? (
				<UnsupportedInForm supports="either a fixed upstream model or a model transformation" />
			) : null}
			<LostFieldsWarning lost={merged.lost} />
			{wizard ? (
				<>
					<ModelStep
						number={1}
						title="Provider"
						open={step === 1}
						done={providerSelected && reached > 1}
						summary={
							model.provider ? (
								<>
									<ProviderIcon provider={providerLabel(model.provider) as ProviderName} />
									{providerReferenceName(model.provider) ??
										providerDisplayName(providerLabel(model.provider))}
								</>
							) : null
						}
						onOpen={() => openStep(1)}
					>
						{providerEditor('provider')}
						<div className="model-step-actions">
							<Button
								type="primary"
								disabled={!providerSelected}
								onClick={() => openStep(providerReferenceName(model.provider) ? 3 : 2)}
							>
								Continue
							</Button>
						</div>
					</ModelStep>
					<ModelStep
						number={2}
						title="Connect"
						open={step === 2}
						done={reached > 2}
						locked={Boolean(providerReferenceName(model.provider))}
						summary={credentialSummary(model)}
						onOpen={() => openStep(2)}
					>
						{providerEditor('credentials')}
						<div className="model-step-actions">
							<Button type="primary" onClick={continueToModels}>
								Continue
							</Button>
						</div>
					</ModelStep>
					<ModelStep
						number={3}
						title="Models"
						open={step === 3}
						done={reached > 2}
						summary={<code>{model.name}</code>}
						onOpen={() => openStep(3)}
					>
						{modelFields}
					</ModelStep>
				</>
			) : (
				<>
					{providerEditor()}
					{providerSelected ? modelFields : null}
				</>
			)}
			{providerSelected && (!wizard || reached > 2) ? (
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title="Advanced"
					description="Match conditions and model-specific policies"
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
			) : null}

			{providerSelected && warnings.length && (!wizard || saveAttempted) ? (
				<div className="model-warning-block">
					<StatusBanner state="warn" title="Model warnings">
						<ul>
							{warnings.map(warning => (
								<li key={warning}>{warning}</li>
							))}
						</ul>
					</StatusBanner>
				</div>
			) : null}
			{policyError ? (
				<StatusBanner state="bad" title="Invalid model policies">
					{policyError}
				</StatusBanner>
			) : null}
		</Drawer>
	);
}

type UpstreamModelMode = 'incoming' | 'explicit' | 'strip' | 'custom';
type ModelStepNumber = 1 | 2 | 3;

function ModelStep(props: {
	number: ModelStepNumber;
	title: string;
	open: boolean;
	done: boolean;
	locked?: boolean;
	summary?: ReactNode;
	onOpen: () => void;
	children: ReactNode;
}) {
	const folded = !props.open && props.done;
	return (
		<section className={['model-step', props.open ? 'open' : null].filter(Boolean).join(' ')}>
			<div className="model-step-header">
				<span className={['model-step-number', folded ? 'done' : null].filter(Boolean).join(' ')}>
					{folded ? <Check size={14} /> : props.number}
				</span>
				<h3>{props.title}</h3>
				{folded ? <span className="model-step-summary">{props.summary}</span> : null}
				{folded && !props.locked ? (
					<Button size="small" onClick={props.onOpen}>
						Edit
					</Button>
				) : null}
			</div>
			{props.open ? <div className="model-step-body">{props.children}</div> : null}
		</section>
	);
}

function editableAwsSummary(model: LlmModel) {
	return canonicalProviderName(providerLabel(model.provider)) === 'bedrock'
		? awsCredentialSummary(model.auth)
		: null;
}

function incompleteOAuthClientCredentials(auth: LlmModel['auth']) {
	if (typeof auth !== 'object' || !auth || !('oauthClientCredentials' in auth)) return false;
	const cc = auth.oauthClientCredentials;
	const clientAuth: Record<string, unknown> =
		isRecord(cc) && isRecord(cc.clientAuth) ? cc.clientAuth : {};
	const secret =
		clientAuth.method === 'privateKeyJwt' ? clientAuth.signingKey : clientAuth.clientSecret;
	return (
		typeof clientAuth.clientId !== 'string' ||
		!clientAuth.clientId.trim() ||
		!(typeof secret === 'string' ? secret.trim() : isRecord(secret) && secret.file)
	);
}

function credentialSummary(model: LlmModel) {
	const reference = providerReferenceName(model.provider);
	if (reference) return `Uses ${reference} credentials`;
	const key = model.params?.apiKey;
	if (typeof key === 'string') return key.startsWith('$') ? `Env var ${key.slice(1)}` : 'API key';
	if (key && typeof key === 'object' && 'file' in key) return `File ${key.file}`;
	const aws = editableAwsSummary(model);
	if (aws) return aws;
	if (isPassthroughAuth(model.auth)) return 'Passthrough';
	if (typeof model.auth === 'object' && model.auth && 'oauthClientCredentials' in model.auth) {
		return canonicalProviderName(providerLabel(model.provider)) === 'databricks'
			? 'Service principal'
			: 'OAuth client credentials';
	}
	if (model.auth) return 'Custom credentials';
	return 'No API key';
}
type ExposeMode = 'all' | 'single' | 'custom';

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
	const stripLabel = prefix ? `Strip ${prefix.slice(0, -1)}/` : 'Strip prefix';
	return (
		<>
			<FieldGroup
				label="Outgoing model"
				tooltip={props.help.field<LocalLLMParams>('LocalLLMParams', 'model')}
			>
				<SegmentedControl<UpstreamModelMode>
					ariaLabel="Outgoing model"
					value={mode}
					options={[
						{ value: 'incoming', label: 'Same as requested' },
						{ value: 'explicit', label: 'Explicit' },
						...(prefix ? [{ value: 'strip' as const, label: stripLabel }] : []),
						{ value: 'custom', label: 'Custom' }
					]}
					onChange={props.setMode}
				/>
			</FieldGroup>

			{mode === 'explicit' ? (
				<Field
					label="Explicit outgoing model"
					tooltip={props.help.field<LocalLLMParams>('LocalLLMParams', 'model')}
				>
					<CatalogModelSelector
						ariaLabel="Explicit outgoing model"
						value={props.explicitModel}
						provider={props.provider}
						onChange={props.setExplicitModel}
						placeholder="gpt-4.1-mini"
					/>
				</Field>
			) : null}
			{mode === 'custom' ? (
				<FieldGroup
					label="Model CEL expression"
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
	return (
		<CollapsiblePolicySection
			icon={<SlidersHorizontal size={17} />}
			title="Model policies"
			description={modelPolicySummary({ ...props.model, ...patch.value })}
		>
			<div className="policy-editor-stack">
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title="Transformation"
					description={
						Object.keys(props.transformation).length
							? `${Object.keys(props.transformation).length} fields configured`
							: 'No fields configured'
					}
					defaultOpen={transformationEnabled}
				>
					<KeyValueEditor
						label="LLM request fields"
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'transformation')}
						values={props.transformation}
						keyPlaceholder="field name"
						valuePlaceholder="CEL expression"
						valueKind="cel"
						onChange={props.setTransformation}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title="Final transformation"
					description={
						Object.keys(props.finalTransformation).length
							? `${Object.keys(props.finalTransformation).length} fields configured`
							: 'No fields configured'
					}
					defaultOpen={finalTransformationEnabled}
				>
					<KeyValueEditor
						label="Provider request fields"
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'finalTransformation')}
						values={props.finalTransformation}
						keyPlaceholder="field name"
						valuePlaceholder="CEL expression"
						valueKind="cel"
						onChange={props.setFinalTransformation}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<FileText size={17} />}
					title="Default request values"
					description={props.defaultsText.trim() ? 'Defaults configured' : 'No defaults configured'}
					defaultOpen={defaultsEnabled}
				>
					<YamlMappingEditor
						label="Defaults YAML"
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'defaults')}
						value={props.defaultsText}
						onChange={props.setDefaultsText}
						placeholder="temperature: 0.2"
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<FileText size={17} />}
					title="Override request values"
					description={
						props.overridesText.trim() ? 'Overrides configured' : 'No overrides configured'
					}
					defaultOpen={overridesEnabled}
				>
					<YamlMappingEditor
						label="Overrides YAML"
						tooltip={props.help.field<LlmModel>('LocalLLMModels', 'overrides')}
						value={props.overridesText}
						onChange={props.setOverridesText}
						placeholder="stream: false"
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title="Request headers"
					description={headerModifierSummary(props.requestHeaders, 'request')}
					defaultOpen={Boolean(props.model.requestHeaders)}
				>
					<HeaderModifierEditor
						value={props.requestHeaders}
						help={props.help}
						onChange={props.setRequestHeaders}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title="Response headers"
					description={headerModifierSummary(props.responseHeaders, 'response')}
					defaultOpen={Boolean(props.model.responseHeaders)}
				>
					<HeaderModifierEditor
						value={props.responseHeaders}
						help={props.help}
						onChange={props.setResponseHeaders}
					/>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<Activity size={17} />}
					title="Health"
					description={healthSummary(props.health)}
					defaultOpen={Boolean(props.model.health)}
				>
					<HealthFields health={props.health} help={props.help} onChange={props.setHealth} />
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<ShieldCheck size={17} />}
					title="Authorization"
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
							<Button onClick={() => props.setAuthorization(null)}>Clear authorization</Button>
						) : null}
					</div>
				</CollapsiblePolicySection>
				<CollapsiblePolicySection
					icon={<SlidersHorizontal size={17} />}
					title="Prompt caching"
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
			error: error instanceof Error ? error.message : 'Invalid policy configuration'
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
	return policies.length ? `${policies.length} configured` : 'No model policies configured';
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
	const totalWeight = weightedTargets.reduce((sum, target) => sum + (target.weight ?? 1), 0);
	const failoverTargets = model.routing.failover?.targets ?? [];
	const conditionalTargets = model.routing.conditional?.targets ?? [];
	// Weighted and conditional targets may point at other virtual models; failover targets may not.
	const nestedVirtualModels = props.virtualModels
		.map(virtualModel => virtualModel.name)
		.filter(name => name !== model.name && name !== props.previousName);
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
		conditionalTargets.some((target, index) =>
			target.when == null ? index !== conditionalTargets.length - 1 : !target.when.trim()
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
			targets[index] = { ...targets[index], ...patch };
			return { ...current, routing: { conditional: { targets } } };
		});
	}

	return (
		<Drawer
			title={props.previousName ? 'Edit virtual model' : 'Add virtual model'}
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
					diffTitle="Virtual model resource diff"
					saveLabel="Save virtual model"
					saving={props.saving}
					saveDisabled={saveDisabled}
					onCancel={requestClose}
					onSave={() => props.onSave(preview ?? model, props.previousName)}
				/>
			)}
		>
			{strategy ? null : (
				<UnsupportedInForm supports="weighted, failover, and conditional routing" />
			)}
			<LostFieldsWarning lost={merged.lost} />
			<Field
				label="Virtual model name"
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
				label="Routing strategy"
				tooltip={props.help.field<LlmVirtualModel>('LocalLLMVirtualModel', 'routing')}
			>
				<SegmentedControl<VirtualRoutingStrategy | ''>
					ariaLabel="Routing strategy"
					value={strategy ?? ''}
					options={[
						{ value: 'weighted', label: 'Weighted' },
						{ value: 'failover', label: 'Failover' },
						{ value: 'conditional', label: 'Conditional' }
					]}
					onChange={next => next && setStrategy(next)}
				/>
			</FieldGroup>

			{strategy === 'weighted' ? (
				<FieldGroup
					label="Weighted targets"
					tooltip={props.help.field<LocalLLMWeightedRouting>('LocalLLMWeightedRouting', 'targets')}
				>
					<div className="target-list">
						<div className="weighted-target-header" aria-hidden>
							<span>Model</span>
							<span>Weight</span>
							<span>Share</span>
						</div>
						{weightedTargets.map((target, index) => {
							const share = Math.round(((target.weight ?? 1) / totalWeight) * 100);
							return (
								<div className="target-row weighted" key={weightedRows.keys[index]}>
									<ModelTargetCombobox
										ariaLabel="Model"
										value={target.model}
										baseModels={props.baseModels}
										virtualModels={nestedVirtualModels}
										providers={props.providers}
										onChange={value => updateWeighted(index, { model: value })}
									/>
									<InputNumber
										aria-label="Weight"
										value={target.weight ?? 1}
										onChange={weight => updateWeighted(index, { weight: weight || 1 })}
										min={1}
									/>
									<div className="weighted-target-share" title={`${share}% of requests`}>
										<span>{share}%</span>
										<div className="weighted-target-bar">
											<div style={{ width: `${share}%` }} />
										</div>
									</div>
									<Button
										danger
										aria-label="Remove target"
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
							);
						})}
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
						Add target
					</Button>
				</FieldGroup>
			) : strategy === 'failover' ? (
				<FieldGroup
					label="Try in order"
					tooltip={props.help.field<LocalLLMFailoverRouting>('LocalLLMFailoverRouting', 'targets')}
				>
					<ol className="route-steps">
						{failoverGroups.map((group, groupIndex) => (
							<FailoverStep
								key={failoverRows.keys[groupIndex]}
								group={group}
								groupIndex={groupIndex}
								baseModels={props.baseModels}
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
					</ol>
					<Button
						icon={<Plus size={16} />}
						onClick={() =>
							updateFailoverGroups([
								...failoverGroups,
								[{ model: defaultTarget, priority: failoverGroups.length }]
							])
						}
					>
						Add fallback
					</Button>
				</FieldGroup>
			) : (
				<FieldGroup
					label="Rules"
					tooltip={props.help.field<LocalLLMConditionalRouting>(
						'LocalLLMConditionalRouting',
						'targets'
					)}
				>
					<ol className="route-steps">
						{conditionalTargets.map((target, index) => {
							// A target without a condition is the fallback; a rule keeps its editor while blank.
							const isFallback = target.when == null;
							return (
								<li className="route-step" key={conditionalRows.keys[index]}>
									<span className="route-step-marker">
										{isFallback ? <CornerDownRight size={14} /> : index + 1}
									</span>
									<div className="route-step-body">
										<div className="route-step-head">
											<span className="route-step-title">
												{!isFallback
													? 'If'
													: conditionalTargets.length === 1
														? 'Always use'
														: 'Otherwise, use'}
											</span>
											<Button
												danger
												size="small"
												type="text"
												aria-label={isFallback ? 'Remove fallback' : `Remove rule ${index + 1}`}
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
										</div>
										{isFallback ? null : (
											<>
												<MiniMonacoEditor
													className="route-step-condition"
													language="cel"
													value={target.when ?? ''}
													onChange={value => updateConditional(index, { when: value })}
													placeholder='json(request.body).route == "code"'
												/>
												<span className="route-step-title">then use</span>
											</>
										)}
										<ModelTargetCombobox
											ariaLabel="Model"
											value={target.model}
											baseModels={props.baseModels}
											virtualModels={nestedVirtualModels}
											providers={props.providers}
											onChange={value => updateConditional(index, { model: value })}
										/>
									</div>
								</li>
							);
						})}
					</ol>
					{hasInvalidConditionalFallback ? (
						<StatusBanner state="warn" title="Every rule needs a condition." />
					) : null}
					<div className="button-row">
						<Button
							icon={<Plus size={16} />}
							onClick={() =>
								setModel(current => {
									const targets = current.routing.conditional?.targets ?? [];
									const fallback = targets.findIndex(item => item.when == null);
									const at = fallback < 0 ? targets.length : fallback;
									const rule = { when: '', model: defaultTarget };
									return {
										...current,
										routing: {
											conditional: {
												targets: [...targets.slice(0, at), rule, ...targets.slice(at)]
											}
										}
									};
								})
							}
						>
							Add rule
						</Button>
						{conditionalTargets.some(target => target.when == null) ? null : (
							<Button
								icon={<Plus size={16} />}
								onClick={() =>
									setModel(current => ({
										...current,
										routing: {
											conditional: {
												targets: [
													...(current.routing.conditional?.targets ?? []),
													{ model: defaultTarget }
												]
											}
										}
									}))
								}
							>
								Add otherwise
							</Button>
						)}
					</div>
				</FieldGroup>
			)}
		</Drawer>
	);
}

function FailoverStep(props: {
	group: FailoverVirtualTarget[];
	groupIndex: number;
	baseModels: LlmModel[];
	providers: LlmProvider[];
	defaultTarget: string;
	onChange: (group: FailoverVirtualTarget[]) => void;
	onRemove: () => void;
}) {
	const rows = useRowKeys(props.group.length);
	return (
		<li className="route-step">
			<span className="route-step-marker">{props.groupIndex + 1}</span>
			<div className="route-step-body">
				<div className="route-step-head">
					<span className="route-step-title">
						{props.groupIndex === 0 ? 'Try first' : 'If that fails, try'}
					</span>
				</div>
				{props.group.map((target, targetIndex) => (
					<div className="target-row failover" key={rows.keys[targetIndex]}>
						<ModelTargetCombobox
							ariaLabel="Model"
							value={target.model}
							baseModels={props.baseModels}
							virtualModels={[]}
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
							type="text"
							aria-label="Remove target"
							onClick={() => {
								// A step without targets is removed.
								if (props.group.length === 1) {
									props.onRemove();
									return;
								}
								rows.remove(targetIndex);
								props.onChange(
									props.group.filter((_, groupTargetIndex) => groupTargetIndex !== targetIndex)
								);
							}}
							icon={<Trash2 size={15} />}
						/>
					</div>
				))}
				{props.group.length > 1 ? (
					<span className="route-step-hint">Requests are spread across these models.</span>
				) : null}
				<Button
					type="link"
					size="small"
					className="route-step-add"
					icon={<Plus size={14} />}
					onClick={() =>
						props.onChange([
							...props.group,
							{ model: props.defaultTarget, priority: props.groupIndex }
						])
					}
				>
					Add a model to this step
				</Button>
			</div>
		</li>
	);
}

function ProviderBadge(props: { provider: ProviderName }) {
	return (
		<Tag className="provider-badge" icon={<ProviderIcon provider={props.provider} />}>
			{providerDisplayName(props.provider)}
		</Tag>
	);
}

function OutgoingModel(props: { model: LlmModel; providers: LlmProvider[] }) {
	const outgoing = outgoingModel(props.model, props.providers);
	if (outgoing?.kind === 'fixed') return <>{outgoing.value}</>;
	if (outgoing?.kind === 'expression') {
		return (
			<Tooltip content={outgoing.value}>
				<span className="muted">CEL expression</span>
				<span className="visually-hidden">: {outgoing.value}</span>
			</Tooltip>
		);
	}
	return <span className="muted">Same as requested</span>;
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
				{reference} <span className="muted">reference</span>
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
	if (props.warnings > 0) return <Tag color="warning">{props.warnings} warnings</Tag>;
	if (props.model.auth && !editableAwsSummary(props.model) && !isPassthroughAuth(props.model.auth))
		return <Tag>Custom auth detected</Tag>;
	if (policies.length > 0)
		return (
			<Tag color="success">
				{policies.length} {policies.length === 1 ? 'policy' : 'policies'}
			</Tag>
		);
	return <Tag>none</Tag>;
}

function parseOptionalYamlMapping(text: string) {
	const trimmed = text.trim();
	if (!trimmed || trimmed === '{}') return null;
	const parsed = parseYamlText(trimmed);
	if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
		throw new Error('Expected a YAML mapping.');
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

function initialExposeMode(model: LlmModel, upstreamMode: UpstreamModelMode): ExposeMode {
	if (model.displayName || (model.params?.model && model.transformation?.model)) return 'custom';
	if (!model.name) return model.params?.model || model.transformation?.model ? 'custom' : 'all';
	if (model.name === defaultIncomingModelMatch(model.provider) && upstreamMode === 'strip')
		return 'all';
	if (!isWildcardModelName(model.name) && upstreamMode === 'incoming') return 'single';
	return 'custom';
}

function routingUpstream(model: LlmModel, providers: LlmProvider[]): RoutingUpstream {
	const source = model.provider ? outgoingModel(model, providers) : null;
	if (source?.kind === 'fixed') return { kind: 'fixed', model: source.value };
	if (source?.kind === 'expression') {
		const prefix = stripPrefixCandidate(model.name);
		return prefix && source.value === stripPrefixExpression(prefix)
			? { kind: 'strip', prefix }
			: { kind: 'expression' };
	}
	return { kind: 'same' };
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
	if (!rules.length) return 'No authorization rules configured';
	return `${rules.length} ${rules.length === 1 ? 'rule' : 'rules'} configured`;
}
