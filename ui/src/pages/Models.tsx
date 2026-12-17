import { useMutation } from '@tanstack/react-query';
import { Button, Input, InputNumber, type MenuProps, Tag } from 'antd';
import {
	Activity,
	ArrowDown,
	ArrowUp,
	Boxes,
	Braces,
	Check,
	CircleAlert,
	CircleCheck,
	CornerDownRight,
	Database,
	FileOutput,
	FilePenLine,
	FileText,
	GitBranch,
	LoaderCircle,
	Pencil,
	Play,
	Plus,
	ShieldCheck,
	Trash2
} from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';

import type { ConfigResource } from '@/api/configResourcesApi';
import { testChatModel } from '@/api/playgroundApi';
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
	EmptyState,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	SegmentedControl,
	StatusBanner,
	StepFields,
	Tooltip
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { AdvancedStep, SetupStep } from '@/components/SetupStep';
import {
	isDatabaseConfigResource,
	makeEmptyLlmProvider,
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
import { llmGatewayOrigin } from '@/gatewayUrls';
import {
	resetFinishedSaves,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLlmClientAuth,
	useLoadedRow,
	useRuntimeInfo,
	useUpsertConfigResource
} from '@/hooks';
import { modelLabel, modelOptionValue, modelSubtitle } from '@/modelLabel';
import {
	catalogProviderName,
	isWildcardModelName,
	selectedConfiguredModelName
} from '@/modelResolution';
import { outgoingModel } from '@/outgoingModel';
import { DumpModelsView } from '@/pages/models/DumpModelsView';
import { useModelActivity } from '@/pages/models/ModelActivity';
import { ModelInventory } from '@/pages/models/ModelInventory';
import { ModelMatchesEditor, normalizeMatches } from '@/pages/models/ModelMatchesEditor';
import {
	headerModifierSummary,
	healthSummary,
	PromptCachingEditor,
	promptCachingSummary,
	YamlMappingEditor
} from '@/pages/models/ModelPolicyEditors';
import {
	ModelRoutingPreview,
	type RoutingUpstream,
	useModelRoutingPreview
} from '@/pages/models/ModelRoutingPreview';
import { ModelTargetCombobox } from '@/pages/models/ModelTargetCombobox';
import {
	clearModelSearch,
	type ModelHash,
	modelFromProviderReference,
	modelHashFromUrl,
	providerFromUrl,
	setModelHash
} from '@/pages/models/modelRouteState';
import {
	connectionErrors,
	isPassthroughAuth,
	ProviderConfigEditor
} from '@/pages/models/ProviderConfigEditor';
import { ProviderEditor } from '@/pages/models/ProviderEditor';
import {
	defaultVirtualTargetModel,
	failoverTargetGroups,
	isIncompleteWildcardTarget,
	virtualModelStrategy,
	virtualModelSummary
} from '@/pages/models/virtualModelUtils';
import { ReadonlyModeBanner } from '@/pages/traffic/TrafficConfigDumpPanel';
import {
	AuthorizationRules,
	type AuthzRule,
	buildAuthorization,
	initialRules,
	validateRules
} from '@/policies/AuthorizationPolicyEditor';
import { backendAuthKind, backendAuthLabel } from '@/policies/backendAuth';
import { awsCredentialSummary } from '@/policies/backendAuth/awsAssumeRole';
import { HealthFields } from '@/policies/HealthPolicyEditor';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, parseYamlText, toYamlText } from '@/policies/policyUtils';
import {
	buildHeaderModifier,
	buildTransformation,
	ExpressionFields,
	HeaderModifierEditor,
	type HeaderRow,
	headerRows,
	type TransformationRow
} from '@/policies/TransformationFields';
import { canonicalProviderName } from '@/providerName';
import { randomUuid } from '@/randomUuid';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type { LlmModel, LlmProvider, LlmVirtualModel, ProviderName } from '@/types';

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
	const endpoint = runtime.data?.config?.endpoints.llm;
	const sameOrigin = endpoint?.kind === 'sameOrigin';
	const auth = useLlmClientAuth({ enabled: sameOrigin });
	const useSession = auth.acceptsSession && !!runtime.data?.user?.canLogout;
	const testConnection =
		sameOrigin && auth.readyForTest && (!auth.requiresCredential || useSession)
			? { baseUrl: llmGatewayOrigin(endpoint), useSession }
			: undefined;
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const [editing, setEditing] = useState<{
		previousId?: string;
		editorKey?: string;
		row?: ConfigResource;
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
		kind: 'model' | 'virtual model' | 'provider';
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
	const pendingModelSave = useRef<LlmModel | null>(null);
	const editorKey = editing?.editorKey ?? activeEditing?.previousId ?? 'new';
	const activeVirtualEditing =
		editingVirtual ??
		(modelHash?.kind === 'add' && modelHash.type === 'virtual'
			? { model: makeEmptyVirtualModel(defaultVirtualTargetModel(models)) }
			: null);
	const providerNameToEdit = modelHash?.kind === 'provider' ? modelHash.name : undefined;
	const activeProvider =
		modelHash?.kind === 'provider' && !providerQuery.forbidden
			? providerNameToEdit
				? providers.find(provider => provider.name === providerNameToEdit)
				: makeEmptyLlmProvider()
			: undefined;
	const providerRow = useLoadedRow(providerResources, 'llm.provider', providerNameToEdit);
	const referenced = new Map<string, number>();
	for (const model of models) {
		const name = providerReferenceName(model.provider);
		if (name) referenced.set(name, (referenced.get(name) ?? 0) + 1);
	}
	const standaloneProviders = (providerResources ?? []).filter(
		({ value }) => !referenced.has(value.name)
	);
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
	const deleteTarget = {
		model: { resources: modelResources, kind: 'llm.model' },
		'virtual model': { resources: virtualModelResources, kind: 'llm.virtualModel' },
		provider: { resources: providerResources, kind: 'llm.provider' }
	} as const;
	const { resources: deleteResources, kind: deleteKind } = deleteTarget[deleting?.kind ?? 'model'];
	const deletingRow = useLoadedRow(deleteResources, deleteKind, deleting?.id);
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
			pendingModelSave.current = null;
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
	const saveError = upsertResource.error?.message ?? deleteResource.error?.message ?? null;
	const saved = upsertResource.isSuccess || deleteResource.isSuccess;

	function openModelEditor(model: LlmModel) {
		resetSaves();
		setEditing(null);
		setModelHashState({ kind: 'edit', modelId: modelIdentity(model) });
		setModelHash({ kind: 'edit', modelId: modelIdentity(model) }, 'push');
	}

	function openProvider(name?: string) {
		resetSaves();
		clearModelSearch();
		const hash: ModelHash = { kind: 'provider', name };
		setModelHashState(hash);
		setModelHash(hash, 'push');
	}
	function closeProvider() {
		resetSaves();
		setModelHashState(null);
		setModelHash(null, 'replace');
	}
	function saveProvider(provider: LlmProvider, previousId?: string) {
		upsertResource.mutate(
			{ kind: 'llm.provider', value: provider, previousId, row: providerRow },
			{ onSuccess: closeProvider }
		);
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
		pendingModelSave.current = null;
		resetFinishedSaves(upsertResource, deleteResource);
	}

	function saveModel(model: LlmModel, afterSave?: () => void) {
		if (hybrid) model = { ...model, id: model.id ?? editing?.model.id ?? randomUuid() };
		// Keep the editor mounted if a rename removes the old name during refetch.
		if (afterSave && !editing && activeEditing) setEditing(activeEditing);
		pendingModelSave.current = model;
		upsertResource.mutate(
			{
				kind: 'llm.model',
				value: model,
				previousId: activeEditing?.previousId,
				row: editing?.row ?? editingRow
			},
			{
				onSuccess: response => {
					if (pendingModelSave.current !== model) return;
					pendingModelSave.current = null;
					if (!afterSave) return closeModelEditor();
					const previousId = modelIdentity(model);
					setEditing({ model, previousId, editorKey, row: response.resources[0] });
					clearModelSearch();
					setModelHashState({ kind: 'edit', modelId: previousId });
					setModelHash({ kind: 'edit', modelId: previousId }, 'replace');
					afterSave();
				}
			}
		);
	}

	function saveVirtualModel(model: LlmVirtualModel, previousName?: string) {
		upsertResource.mutate(
			{ kind: 'llm.virtualModel', value: model, previousId: previousName, row: editingVirtualRow },
			{ onSuccess: closeVirtualModelEditor }
		);
	}

	function confirmDelete() {
		if (!deleting) return;
		deleteResource.mutate(
			{ kind: deleteKind, id: deleting.id, row: deletingRow },
			{ onSuccess: () => setDeleting(null) }
		);
	}

	function providerButton(provider: LlmProvider) {
		const count = referenced.get(provider.name) ?? 0;
		const details = ['Edit provider'];
		if (hybrid)
			details.push(
				isDatabaseConfigResource(providerResources, 'llm.provider', provider.name)
					? 'Database'
					: 'File'
			);
		if (!modelQuery.forbidden) details.push(count === 1 ? '1 model' : `${count} models`);
		return (
			<Tooltip content={details.join(' · ')}>
				<button
					type="button"
					className="provider-badge inventory-provider"
					aria-label={`Edit provider ${provider.name}`}
					onClick={() => openProvider(provider.name)}
				>
					<ProviderIcon provider={providerLabel(provider.provider) as ProviderName} />
					<span>{provider.name}</span>
					<Pencil size={12} />
				</button>
			</Tooltip>
		);
	}

	return (
		<div className="page-stack">
			<PageHeader
				title="LLM Models"
				description="Configure the models callers can request and the providers that serve them."
				actions={
					<div className="button-row">
						{!providerQuery.forbidden && (
							<Button icon={<Boxes size={16} />} onClick={() => openProvider()}>
								Add provider
							</Button>
						)}
						{!virtualModelQuery.forbidden && (
							<Button icon={<GitBranch size={16} />} onClick={openNewVirtualModel}>
								Add virtual model
							</Button>
						)}
						{!modelQuery.forbidden && (
							<Button type="primary" icon={<Plus size={16} />} onClick={openNewModel}>
								Add model
							</Button>
						)}
					</div>
				}
			/>

			{saveError && !activeEditing && !activeVirtualEditing && !activeProvider ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}
			{saved && !activeEditing ? <StatusBanner state="ok" title="Configuration saved" /> : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title="Loading models" />
				) : error ? (
					<StatusBanner state="bad" title="Configuration API unavailable">
						{error.message}
					</StatusBanner>
				) : modelQuery.forbidden && virtualModelQuery.forbidden && !standaloneProviders.length ? (
					<EmptyState
						title="Models are hidden"
						description="Your access does not include viewing models."
					/>
				) : modelRows.length === 0 && !standaloneProviders.length ? (
					<EmptyState
						title="No models configured"
						description="Create the first model to make LLM traffic available through the gateway."
						action={
							<div className="button-row">
								{!modelQuery.forbidden && (
									<Button type="primary" icon={<Plus size={16} />} onClick={openNewModel}>
										Add model
									</Button>
								)}
								{!virtualModelQuery.forbidden && (
									<Button icon={<GitBranch size={16} />} onClick={openNewVirtualModel}>
										Add virtual model
									</Button>
								)}
							</div>
						}
					/>
				) : (
					<ModelInventory
						traffic={Boolean(activity)}
						unassigned={standaloneProviders.map(({ value: provider, source }) => {
							const fileOwned = hybrid && source === 'file';
							return {
								name: provider.name,
								badge: providerButton(provider),
								source: hybrid ? (source === 'database' ? 'Database' : 'File') : undefined,
								destination: provider.params?.model,
								add: modelQuery.forbidden ? (
									'Model usage hidden'
								) : (
									<Button
										type="link"
										className="inventory-add-model"
										icon={<Plus size={14} />}
										aria-label={`Add model using provider ${provider.name}`}
										onClick={() => {
											resetSaves();
											setEditing({ model: modelFromProviderReference(provider.name) });
										}}
									>
										Add model
									</Button>
								),
								remove: (
									<Tooltip
										content={
											modelQuery.forbidden
												? 'Model usage is hidden'
												: fileOwned
													? 'File-owned providers cannot be deleted here'
													: 'Delete provider'
										}
									>
										<Button
											type="text"
											danger
											aria-label={`Delete provider ${provider.name}`}
											disabled={modelQuery.forbidden || fileOwned || saving}
											icon={<Trash2 size={15} />}
											onClick={() =>
												setDeleting({ kind: 'provider', id: provider.name, name: provider.name })
											}
										/>
									</Tooltip>
								)
							};
						})}
						items={modelRows.map(row => {
							const fileOwned = Boolean(hybrid) && row.source === 'file';
							const option =
								row.kind === 'virtual'
									? row.model.name
									: modelOptionValue(models, models.indexOf(row.model));
							const shared =
								row.kind === 'model' ? providerReferenceName(row.model.provider) : null;
							const sharedProvider = shared ? providers.find(p => p.name === shared) : undefined;
							const providerName =
								row.kind === 'virtual'
									? 'Virtual'
									: (shared ?? providerDisplayName(providerLabel(row.model.provider)));
							const upstream = row.kind === 'model' ? routingUpstream(row.model, providers) : null;
							const routing = row.kind === 'virtual' ? row.model.routing : null;
							const targets = (
								routing?.weighted ??
								routing?.conditional ??
								routing?.failover
							)?.targets?.map(target => target.model);
							const destination =
								row.kind === 'virtual' ? (
									targets?.join(' · ') || virtualModelSummary(row.model)
								) : upstream?.kind === 'strip' ? (
									`Strip ${upstream.prefix}`
								) : (
									<OutgoingModel key={option} model={row.model} providers={providers} />
								);
							const strategy = row.kind === 'virtual' ? virtualModelStrategy(row.model) : undefined;
							return {
								key:
									row.kind === 'virtual' ? `virtual:${option}` : `model:${row.model.id ?? option}`,
								name: row.kind === 'virtual' ? row.model.name : modelLabel(row.model),
								subtitle: row.kind === 'model' ? modelSubtitle(row.model) : '',
								group: shared ? `reference:${shared}` : `${row.kind}:${providerName}`,
								providerName,
								match: row.model.name,
								model: row.kind === 'model' ? row.model : undefined,
								warnings: row.kind === 'model' ? modelWarnings(row.model) : [],
								provider:
									row.kind === 'virtual' ? (
										<Tag className="provider-badge" icon={<GitBranch size={14} />}>
											Virtual
										</Tag>
									) : sharedProvider ? (
										providerButton(sharedProvider)
									) : shared ? (
										<Tag className="provider-badge">{shared}</Tag>
									) : (
										<ProviderBadge provider={providerLabel(row.model.provider) as ProviderName} />
									),
								source: hybrid ? (row.source === 'database' ? 'Database' : 'File') : undefined,
								destination: strategy ? `${strategy} · ${destination}` : destination,
								option,
								stats: activity?.get(row.model.name),
								onEdit: () =>
									row.kind === 'virtual'
										? setEditingVirtual({
												previousName: row.model.name,
												model: structuredClone(row.model)
											})
										: openModelEditor(row.model),
								onDelete: () =>
									setDeleting(
										row.kind === 'virtual'
											? { kind: 'virtual model', id: row.model.name, name: row.model.name }
											: { kind: 'model', id: modelIdentity(row.model), name: row.model.name }
									),
								fileOwned,
								saving
							};
						})}
					/>
				)}
			</Panel>

			{activeProvider && (
				<ProviderEditor
					key={providerNameToEdit ?? 'new'}
					initial={activeProvider}
					previousName={providerNameToEdit}
					databaseBacked={
						hybrid &&
						(!providerNameToEdit ||
							isDatabaseConfigResource(providerResources, 'llm.provider', providerNameToEdit))
					}
					help={help}
					saving={saving}
					saveError={upsertResource.error?.message}
					onCancel={closeProvider}
					onSave={saveProvider}
				/>
			)}
			{activeEditing ? (
				<ModelEditor
					key={editorKey}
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
					testConnection={testConnection}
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
					onConfirm={confirmDelete}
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
		transformation: Object.entries(model.transformation ?? {}).filter(
			([field]) => field !== 'model'
		),
		finalTransformation: Object.entries(model.finalTransformation ?? {}),
		health: model.health ?? null,
		defaultsText: optionalMappingYamlText(model.defaults),
		overridesText: optionalMappingYamlText(model.overrides),
		requestHeaders: headerRows(model.requestHeaders),
		responseHeaders: headerRows(model.responseHeaders),
		promptCaching: model.promptCaching ?? null,
		authorization: model.authorization ? initialRules(model.authorization) : null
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
	testConnection?: { baseUrl: string; useSession: boolean };
	onSave: (model: LlmModel, afterSave?: () => void) => void;
}) {
	const [form, setForm] = useState(() => modelFormFrom(props.initial));
	const [initialForm, setInitialForm] = useState(form);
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
	const [saveAttempted, setSaveAttempted] = useState(false);
	const [step, setStep] = useState<ModelStepNumber>(() => {
		if (!props.initial.provider) return 1;
		return props.previousId || providerReferenceName(props.initial.provider) ? 3 : 2;
	});
	const [singleModelName, setSingleModelName] = useState('');

	const [reached, setReached] = useState<ModelStepNumber>(step);
	const { apiKeyError, workspaceError } = connectionErrors(model);
	const invalidConnection = !!(apiKeyError || workspaceError);
	const nameTaken =
		model.name.trim() !== (props.previousId ? props.initial.name : undefined) &&
		props.takenNames.includes(model.name.trim());
	const authorizationErrors = authorization ? validateRules(authorization) : {};
	const firstRuleError = Object.entries(authorizationErrors)[0];
	const policyPatch = buildModelPolicyPatch({
		transformation,
		finalTransformation,
		health,
		defaultsText,
		overridesText,
		requestHeaders,
		responseHeaders,
		promptCaching,
		authorization: firstRuleError
			? source.authorization
			: authorization
				? buildAuthorization(authorization)
				: null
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
	// Literal headers can intentionally carry empty strings.
	if (built && !fixedAndTransformed) {
		if (policyPatch.value.requestHeaders) built.requestHeaders = policyPatch.value.requestHeaders;
		if (policyPatch.value.responseHeaders)
			built.responseHeaders = policyPatch.value.responseHeaders;
	}
	const merged = useMergedEdits(props.previousId ? props.initial : undefined, built, [
		'$defs',
		'LocalLLMModels'
	]);
	const preview = merged.value;
	const reference = providerReferenceName(preview?.provider ?? null);
	const sharedProvider = reference
		? props.providers.find(item => item.name === reference)
		: undefined;
	const provider = sharedProvider?.provider ?? preview?.provider;
	const providerParams = sharedProvider?.params ?? model.params;
	const formats =
		provider && typeof provider === 'object' && 'custom' in provider
			? provider.custom.formats
			: undefined;
	const { testConnection } = props;
	const [testAfterSave, setTestAfterSave] = useState(true);
	const chatTest = useMutation({ mutationFn: testChatModel });
	const providerSelected = Boolean(model.provider);

	function update(patch: Partial<ModelForm>) {
		setForm(current => ({ ...current, ...patch }));
	}

	function setExposeMode(next: ExposeMode) {
		if (exposeMode === 'single') setSingleModelName(model.name);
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
				model: { ...model, name: isWildcardModelName(model.name) ? singleModelName : model.name }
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

	function validateModel() {
		setSaveAttempted(true);
		const blocking = blockingStep();
		if (blocking) openStep(blocking);
		return !blocking && !policyPatch.error && !firstRuleError;
	}

	function save(markRawSaved: () => void) {
		if (!validateModel()) return;
		const value = preview ?? model;
		if (!testAfterSave || !testRequest) return props.onSave(value);
		chatTest.reset();
		props.onSave(value, () => {
			setInitialForm(form);
			markRawSaved();
			chatTest.mutate(testRequest);
		});
	}

	function providerEditor(section: 'provider' | 'credentials') {
		return (
			<ProviderConfigEditor
				section={section}
				provider={model.provider}
				params={model.params}
				auth={model.auth}
				providers={props.providers}
				help={props.help}
				apiKeyError={saveAttempted ? apiKeyError : null}
				workspaceError={saveAttempted ? workspaceError : null}
				onProviderReselect={() => openStep(providerReferenceName(model.provider) ? 3 : 2)}
				onProviderChange={(provider, params) => {
					if (section === 'provider') {
						const next = providerReferenceName(provider) ? 3 : 2;
						setStep(next);
						setReached(next);
						setSaveAttempted(false);
						setSingleModelName('');
					}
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
	const routing = useModelRoutingPreview({
		match: routed.name,
		upstream: routingUpstream(routed, props.providers),
		provider: catalogProvider,
		bedrockRegion:
			provider === 'bedrock' && !providerParams?.bedrockEndpointPreference?.startsWith('mantle')
				? providerParams?.awsRegion
				: undefined,
		configuredModels: props.otherModels
			.filter(
				other =>
					!isWildcardModelName(other.name) &&
					JSON.stringify(other.provider) === JSON.stringify(model.provider)
			)
			.map(other => other.name),
		onCustomize: exposeMode === 'custom' ? undefined : () => setExposeMode('custom')
	});
	const routingPreview = <ModelRoutingPreview {...routing} />;
	const requested = routing.example.trim();
	const readyToSave = reached >= 3;
	const testRequest =
		readyToSave &&
		testConnection &&
		requested &&
		!isWildcardModelName(requested) &&
		routed.visibility !== 'internal' &&
		!routed.matches?.length &&
		routing.supportsChat &&
		(!formats?.length ||
			formats.some(
				({ type }) =>
					type === 'completions' ||
					(!routed.passthrough && (type === 'messages' || type === 'generateContent'))
			)) &&
		(!routing.wildcard ||
			(!props.takenNames.includes(requested) &&
				selectedConfiguredModelName(requested, [...props.otherModels, routed]) === routed.name))
			? { ...testConnection, model: requested, disableReasoning: routing.disableReasoning }
			: null;
	const dirty = JSON.stringify(form) !== JSON.stringify(initialForm);
	const currentTest = chatTest.variables?.model === requested;
	const testing = chatTest.isPending || Boolean(testAfterSave && testRequest && props.saving);
	const target = routing.wildcard ? ` (${requested})` : '';
	const testLabel = `Save and test${target}`;
	const saveMenu: MenuProps = {
		selectable: true,
		selectedKeys: [testAfterSave ? 'test' : 'save'],
		items: [
			{ key: 'test', label: testLabel, icon: <Check size={15} opacity={testAfterSave ? 1 : 0} /> },
			{
				key: 'save',
				label: 'Save model',
				icon: <Check size={15} opacity={testAfterSave ? 0 : 1} />
			}
		],
		onClick: ({ key }) => setTestAfterSave(key === 'test')
	};

	const modelFields = (
		<>
			{nameTaken ? (
				<div className="model-warning-block">
					<StatusBanner state="bad" title={`A model named ${model.name.trim()} already exists`}>
						Edit that model instead, or choose One model or Custom to use a different name.
					</StatusBanner>
				</div>
			) : null}
			<FieldGroup
				className="model-expose-mode"
				label="Models"
				tooltip="Which models clients can request through this entry."
			>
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
			dirty={dirty}
			saving={props.saving}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalLLMModels'],
				value: () => preview ?? model,
				onChange: value => {
					setSingleModelName('');
					setForm(modelFormFrom(value as LlmModel));
					merged.reset(value);
					openStep(3);
				},
				empty: makeEmptyModel()
			}}
			footer={(requestClose, hasChanges, markRawSaved) => {
				const justSaved = !chatTest.isIdle && !hasChanges;
				return (
					<div className="model-save-actions">
						{testing || (justSaved && currentTest) ? (
							<div role="status" className="model-test-status">
								{testing ? (
									<>
										<LoaderCircle size={16} className="spin" />
										{props.saving ? 'Saving…' : `Testing ${chatTest.variables?.model}…`}
									</>
								) : chatTest.isError ? (
									<>
										<CircleAlert size={16} color="var(--bad)" />
										<span style={{ color: 'var(--bad)' }}>
											Saved. Test failed: {chatTest.error.message}
										</span>
									</>
								) : (
									<>
										<CircleCheck size={16} color="var(--ok)" />
										<span style={{ color: 'var(--ok)' }}>Connection successful.</span>
									</>
								)}
							</div>
						) : null}
						{justSaved ? (
							<div className="button-row">
								{currentTest && chatTest.isSuccess ? (
									<ButtonLink
										to="/llm/playground"
										search={{
											model: routed.name,
											specificModel: routing.wildcard ? requested : undefined
										}}
										icon={<Play size={15} />}
									>
										Open playground
									</ButtonLink>
								) : testRequest ? (
									<Button disabled={testing} onClick={() => chatTest.mutate(testRequest)}>
										{currentTest && chatTest.isError ? 'Retry test' : 'Test'}
										{target}
									</Button>
								) : null}
								<Button type="primary" onClick={props.onCancel}>
									Done
								</Button>
							</div>
						) : (
							<ConfigDiffSaveActions
								allowHybridWrite={props.databaseBacked}
								resourceDiff={{
									original: props.previousId ? modelConfigForDisplay(props.initial) : {},
									modified: modelConfigForDisplay(preview)
								}}
								diffTitle="Model resource diff"
								saveLabel={testRequest && testAfterSave ? testLabel : 'Save model'}
								saveMenu={testRequest ? saveMenu : undefined}
								saveDisabled={!readyToSave || testing}
								saving={props.saving}
								onCancel={requestClose}
								onSave={() => save(markRawSaved)}
								beforeDiff={validateModel}
							/>
						)}
					</div>
				);
			}}
		>
			{fixedAndTransformed ? (
				<UnsupportedInForm supports="either a fixed upstream model or a model transformation" />
			) : null}
			<LostFieldsWarning lost={merged.lost} />
			<SetupStep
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
			</SetupStep>
			<SetupStep
				number={2}
				title="Connect"
				keepMounted={reached > 1}
				open={step === 2}
				done={reached > 2}
				locked={Boolean(providerReferenceName(model.provider))}
				summary={credentialSummary(model)}
				onOpen={() => openStep(2)}
			>
				<StepFields
					actionLabel={
						model.auth && backendAuthKind(model.auth) === 'oauthTokenExchange'
							? 'Continue to models'
							: undefined
					}
					actionClassName="model-step-actions"
					onComplete={continueToModels}
				>
					{providerEditor('credentials')}
				</StepFields>
			</SetupStep>
			<SetupStep
				number={3}
				title="Models"
				open={step === 3}
				done={reached > 2}
				summary={<code>{model.name}</code>}
				onOpen={() => openStep(3)}
			>
				{modelFields}
			</SetupStep>
			{providerSelected && reached > 2 ? (
				<AdvancedStep>
					<div className="model-advanced-sections">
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
							authorizationErrors={saveAttempted ? authorizationErrors : {}}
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
				</AdvancedStep>
			) : null}

			{saveAttempted && firstRuleError ? (
				<StatusBanner state="bad" title="Invalid authorization">
					{authorization?.length
						? `Rule ${Number(firstRuleError[0]) + 1}: ${firstRuleError[1]}`
						: 'Add a rule or clear authorization.'}
				</StatusBanner>
			) : null}
			{saveAttempted && policyPatch.error ? (
				<StatusBanner state="bad" title="Invalid model policies">
					{policyPatch.error}
				</StatusBanner>
			) : null}
		</Drawer>
	);
}

type UpstreamModelMode = 'incoming' | 'explicit' | 'strip' | 'custom';
type ModelStepNumber = 1 | 2 | 3;

function editableAwsSummary(model: LlmModel) {
	return canonicalProviderName(providerLabel(model.provider)) === 'bedrock'
		? awsCredentialSummary(model.auth)
		: null;
}

function credentialSummary(model: LlmModel) {
	const reference = providerReferenceName(model.provider);
	if (reference) return `Uses ${reference} credentials`;
	const key = model.params?.apiKey;
	if (typeof key === 'string') return key.startsWith('$') ? `Env var ${key.slice(1)}` : 'API key';
	if (key && typeof key === 'object' && 'file' in key) return `File ${key.file}`;
	const aws = editableAwsSummary(model);
	if (aws) return aws;
	if (isPassthroughAuth(model.auth)) return 'Forward JWT';
	if (typeof model.auth === 'object' && model.auth && 'oauthClientCredentials' in model.auth) {
		return canonicalProviderName(providerLabel(model.provider)) === 'databricks'
			? 'Service principal'
			: 'OAuth client credentials';
	}
	if (model.auth) return backendAuthLabel(backendAuthKind(model.auth));
	switch (providerLabel(model.provider)) {
		case 'copilot':
			return 'Built-in Copilot';
		case 'vertex':
			return 'Application Default Credentials';
		case 'azure':
			return 'Default Azure credentials';
		case 'ollama':
			return 'No authentication';
	}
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
					className="model-explicit-outgoing"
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
	transformation: TransformationRow[];
	finalTransformation: TransformationRow[];
	health: LlmModel['health'];
	defaultsText: string;
	overridesText: string;
	requestHeaders: HeaderRow[];
	responseHeaders: HeaderRow[];
	promptCaching: LlmModel['promptCaching'];
	authorization: AuthzRule[] | null;
	authorizationErrors: Record<number, string>;
	setTransformation: (value: TransformationRow[]) => void;
	setFinalTransformation: (value: TransformationRow[]) => void;
	setHealth: (value: LlmModel['health'] | null) => void;
	setDefaultsText: (value: string) => void;
	setOverridesText: (value: string) => void;
	setRequestHeaders: (value: HeaderRow[]) => void;
	setResponseHeaders: (value: HeaderRow[]) => void;
	setPromptCaching: (value: LlmModel['promptCaching'] | null) => void;
	setAuthorization: (value: AuthzRule[] | null) => void;
}) {
	const defaultsEnabled = Boolean(props.model.defaults && Object.keys(props.model.defaults).length);
	const overridesEnabled = Boolean(
		props.model.overrides && Object.keys(props.model.overrides).length
	);
	return (
		<>
			<CollapsiblePolicySection
				icon={<Braces size={17} />}
				title="Transformation"
				description="LLM request fields before provider conversion"
				defaultOpen={props.transformation.length > 0}
			>
				<ExpressionFields value={props.transformation} onChange={props.setTransformation} />
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<FileOutput size={17} />}
				title="Final transformation"
				description="Provider request fields after conversion"
				defaultOpen={props.finalTransformation.length > 0}
			>
				<ExpressionFields
					value={props.finalTransformation}
					onChange={props.setFinalTransformation}
				/>
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<FileText size={17} />}
				title="Default request values"
				description={props.defaultsText.trim() ? 'Defaults configured' : undefined}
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
				icon={<FilePenLine size={17} />}
				title="Override request values"
				description={props.overridesText.trim() ? 'Overrides configured' : undefined}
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
				icon={<ArrowUp size={17} />}
				title="Request headers"
				description={headerModifierSummary(props.requestHeaders)}
				defaultOpen={props.requestHeaders.length > 0}
			>
				<HeaderModifierEditor value={props.requestHeaders} onChange={props.setRequestHeaders} />
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<ArrowDown size={17} />}
				title="Response headers"
				description={headerModifierSummary(props.responseHeaders)}
				defaultOpen={props.responseHeaders.length > 0}
			>
				<HeaderModifierEditor value={props.responseHeaders} onChange={props.setResponseHeaders} />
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
				defaultOpen={Boolean(props.authorization)}
			>
				<div className="policy-editor-stack compact">
					<AuthorizationRules
						rules={props.authorization ?? []}
						errors={props.authorizationErrors}
						onChange={rules =>
							props.setAuthorization(rules.length || props.model.authorization ? rules : null)
						}
					/>
					{props.authorization ? (
						<Button onClick={() => props.setAuthorization(null)}>Clear authorization</Button>
					) : null}
				</div>
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<Database size={17} />}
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
		</>
	);
}

function buildModelPolicyPatch(args: {
	transformation: TransformationRow[];
	finalTransformation: TransformationRow[];
	health: LlmModel['health'];
	defaultsText: string;
	overridesText: string;
	requestHeaders: HeaderRow[];
	responseHeaders: HeaderRow[];
	promptCaching: LlmModel['promptCaching'];
	authorization: LlmModel['authorization'];
}) {
	try {
		const errors: string[] = [];
		const defaults = parseOptionalYamlMapping(args.defaultsText);
		const overrides = parseOptionalYamlMapping(args.overridesText);
		const health = cleanEmpty(args.health) as LlmModel['health'] | undefined;
		const promptCaching = cleanEmpty(args.promptCaching) as LlmModel['promptCaching'] | undefined;
		return {
			value: {
				defaults,
				overrides,
				transformation: buildTransformation(args.transformation, 'transformation', errors),
				finalTransformation: buildTransformation(
					args.finalTransformation,
					'final transformation',
					errors
				),
				requestHeaders: buildHeaderModifier(args.requestHeaders, 'request', errors, 'literal'),
				responseHeaders: buildHeaderModifier(args.responseHeaders, 'response', errors, 'literal'),
				health: health && Object.keys(health).length ? health : null,
				promptCaching: promptCaching && Object.keys(promptCaching).length ? promptCaching : null,
				authorization: args.authorization
			} satisfies Partial<LlmModel>,
			error: errors[0] ?? null
		};
	} catch (error) {
		return {
			value: {},
			error: error instanceof Error ? error.message : 'Invalid policy configuration'
		};
	}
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
		const prefix = strippedModelPrefix(outgoing.value);
		return (
			<Tooltip content={outgoing.value}>
				<span className="muted">{prefix ? `Strip ${prefix}` : 'CEL expression'}</span>
				<span className="visually-hidden">: {outgoing.value}</span>
			</Tooltip>
		);
	}
	return <span className="muted">Same as requested</span>;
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
		const prefix = strippedModelPrefix(source.value);
		return prefix ? { kind: 'strip', prefix } : { kind: 'expression' };
	}
	return { kind: 'same' };
}

function strippedModelPrefix(expression: string) {
	return /^llmRequest\.model\.stripPrefix\(\s*(["'])([^"'\\]+)\1\s*\)$/.exec(
		expression.trim()
	)?.[2];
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

function authorizationSummary(rules: AuthzRule[] | null) {
	if (!rules?.length) return rules ? 'No authorization rules configured' : undefined;
	return `${rules.length} ${rules.length === 1 ? 'rule' : 'rules'} configured`;
}
