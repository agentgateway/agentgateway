import { Button, Checkbox, Input, InputNumber, Table, Tag } from 'antd';
import {
	Bot,
	Check,
	CircleDollarSign,
	Eye,
	EyeOff,
	KeyRound,
	Pencil,
	Plus,
	SlidersHorizontal,
	Tags,
	Trash2,
	X
} from 'lucide-react';
import { Fragment, type ReactNode, useEffect, useMemo, useState } from 'react';

import type { BudgetStatus, BudgetStatusResponse } from '@/api/budgetsApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import { LostFieldsWarning, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import {
	ConfirmDialog,
	Drawer,
	Dropdown,
	EmptyState,
	Field,
	FieldGroup,
	formatNumber,
	formatRelativeTime,
	PageHeader,
	Panel,
	SegmentedControl,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { getApiKeyPolicy, upsertVirtualKey } from '@/config';
import { contentKeys } from '@/contentKeys';
import { hasKeyValue, keyDisplay, keyHintMetadata, keyValue } from '@/credentialDisplay';
import { useStickyQueryParam } from '@/drawerRouteState';
import {
	useBudgetStatus,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpsertConfigResource,
	useUpsertPolicyResource
} from '@/hooks';
import { tr } from '@/i18n';
import {
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { ListEditor } from '@/policies/ListEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { AdvancedSettingRow, CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type { GatewayConfig, LlmApiKeyPolicy, VirtualApiKey, VirtualApiKeyBudget } from '@/types';

const managedMetadataPrefix = 'agentgateway.dev/';
const apiKeyIdMetadata = 'agentgateway.dev/id';
const keyHashSupported = Boolean(globalThis.crypto?.subtle);

function fileOwnedPolicyMessage() {
	return tr('llmOps.keys.fileOwnedPolicyMessage');
}

export function KeysPage() {
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const keyQuery = useConfigResourcesByKind('llm.apiKey');
	const policyQuery = useConfigResourcesByKind('llm.policy');
	const modelQuery = useConfigResourcesByKind('llm.model');
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel');
	const keyResources = useMemo(() => keyQuery.data?.resources ?? [], [keyQuery.data]);
	const keys = useMemo(() => keyResources.map(resource => resource.value), [keyResources]);
	const modelSuggestions = useMemo(
		() =>
			[...(modelQuery.data?.resources ?? []), ...(virtualModelQuery.data?.resources ?? [])]
				.map(resource => resource.value.name)
				.filter((name): name is string => typeof name === 'string'),
		[modelQuery.data, virtualModelQuery.data]
	);
	const policyResource = policyQuery.data?.resources.find(resource => resource.id === 'apiKey');
	const isLoading = runtime.isLoading || keyQuery.isLoading || policyQuery.isLoading;
	const error = runtime.error ?? keyQuery.error ?? policyQuery.error;
	const forbidden = keyQuery.forbidden || policyQuery.forbidden;
	const upsertResource = useUpsertConfigResource();
	const upsertPolicy = useUpsertPolicyResource();
	const deleteResource = useDeleteConfigResource();
	const budgetStatus = useBudgetStatus({
		enabled: keys.some(key => key.budgets?.length)
	});
	const help = useSchemaHelp();
	const policy = (policyResource?.value ?? null) as LlmApiKeyPolicy | null;
	const filePolicyOwned = policyResource?.source === 'file';
	const policyReadOnly = hybrid && filePolicyOwned;
	const [editing, setEditing] = useState<{
		previousKey?: string;
		key: VirtualApiKey;
	} | null>(null);
	const [deleteKey, setDeleteKey] = useState<VirtualApiKey | null>(null);
	const [createdKey, setCreatedKey] = useState<string | null>(null);
	const [disablePolicyOpen, setDisablePolicyOpen] = useState(false);
	const [keyDrawer, setKeyDrawer] = useStickyQueryParam('key');
	const linkedKey = linkedVirtualKey(keyDrawer, keys);
	const activeEditing =
		editing ??
		(keyDrawer === 'new' && policy
			? { key: newVirtualKey() }
			: linkedKey
				? { previousKey: keyValue(linkedKey), key: structuredClone(linkedKey) }
				: null);
	const advancedOpen = keyDrawer === 'settings';
	const saving = upsertResource.isPending || upsertPolicy.isPending || deleteResource.isPending;
	const saveError =
		upsertResource.error?.message ??
		upsertPolicy.error?.message ??
		deleteResource.error?.message ??
		null;
	const unavailable = isLoading || Boolean(error) || forbidden;
	const keyEditorOpen = Boolean(activeEditing) || advancedOpen;
	const fileOwnedEditing = activeEditing
		? !hybrid || (Boolean(activeEditing.previousKey) && !databaseKeyId(activeEditing.key))
		: advancedOpen && !(hybrid && !filePolicyOwned);
	const diffConfig = useRawGatewayConfig({ enabled: keyEditorOpen && fileOwnedEditing });

	function keyResource(key: VirtualApiKey) {
		return keyResources.find(resource => keyValue(resource.value) === keyValue(key));
	}

	function databaseKeyId(key: VirtualApiKey) {
		const resource = keyResource(key);
		return hybrid && resource?.source === 'database' ? resource.id : undefined;
	}

	const editingRow = useLoadedRow(
		keyResources,
		'llm.apiKey',
		keyResources.find(resource => keyValue(resource.value) === activeEditing?.previousKey)?.id
	);
	const deletingRow = useLoadedRow(
		keyResources,
		'llm.apiKey',
		deleteKey ? keyResource(deleteKey)?.id : undefined
	);
	const policyRow = useLoadedRow(
		policyQuery.data?.resources,
		'llm.policy',
		advancedOpen || disablePolicyOpen ? 'apiKey' : undefined
	);

	function saveKey(key: VirtualApiKey, previousKey?: string, createdRawKey?: string) {
		const previous = previousKey ? keys.find(item => keyValue(item) === previousKey) : undefined;
		const previousId = previous ? keyResource(previous)?.id : undefined;
		const value = structuredClone(key);
		if (value.metadata && typeof value.metadata === 'object') {
			value.metadata = withoutServerMetadata(metadataObject(value.metadata));
		}
		upsertResource.mutate(
			{ kind: 'llm.apiKey', value, previousId, row: editingRow },
			{
				onSuccess: response => {
					closeKeyDrawer();
					// A key generated by the gateway is returned once, alongside its hash.
					const saved = response.resources[0]?.value as VirtualApiKey | undefined;
					const generated =
						saved && hasKeyValue(saved) && 'keyHash' in saved ? saved.key : undefined;
					const created = createdRawKey ?? generated;
					if (created) setCreatedKey(created);
				}
			}
		);
	}

	function removeKey(key: VirtualApiKey) {
		const id = keyResource(key)?.id;
		if (!id) return;
		deleteResource.mutate(
			{ kind: 'llm.apiKey', id, row: deletingRow },
			{
				onSuccess: () => setDeleteKey(null)
			}
		);
	}

	function openNewKey() {
		setEditing(null);
		setKeyDrawer('new');
	}

	function openEditKey(key: VirtualApiKey, index: number) {
		setEditing(null);
		setKeyDrawer(virtualKeyUrlRef(key, index));
	}

	function closeKeyDrawer() {
		setEditing(null);
		setKeyDrawer(null, 'replace');
	}

	function disablePolicy() {
		if (policyReadOnly) return;
		const onSuccess = () => {
			setDisablePolicyOpen(false);
			closeKeyDrawer();
		};
		deleteResource.mutate({ kind: 'llm.policy', id: 'apiKey', row: policyRow }, { onSuccess });
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('nav.keys')}
				description={tr('llmOps.keys.pageDescription')}
				actions={
					<div className="button-row">
						{policy ? (
							<>
								<Button
									icon={<SlidersHorizontal size={16} />}
									disabled={unavailable || saving}
									onClick={() => setKeyDrawer('settings')}
								>
									{tr('nav.settings')}
								</Button>
								<Button
									type="primary"
									icon={<Plus size={16} />}
									disabled={unavailable || saving}
									onClick={openNewKey}
								>
									{tr('llmOps.keys.newKey')}
								</Button>
							</>
						) : (
							<Button
								type="primary"
								icon={<KeyRound size={16} />}
								disabled={unavailable || saving}
								onClick={() => setKeyDrawer('settings')}
							>
								{tr('llmOps.keys.enableApiKeyAuth')}
							</Button>
						)}
					</div>
				}
			/>

			{saveError && !activeEditing && !advancedOpen ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{policy && (policy.mode ?? 'optional') !== 'strict' ? (
				<StatusBanner
					state="warn"
					title={tr('llmOps.keys.policyModeBannerTitle', {
						mode: modeLabel(policy.mode ?? 'optional')
					})}
				>
					{tr('llmOps.keys.policyModeBannerBody')}
				</StatusBanner>
			) : null}

			<Panel>
				{isLoading ? (
					<StatusBanner state="loading" title={tr('llmOps.keys.loading')} />
				) : error ? (
					<StatusBanner state="bad" title={tr('llmOps.shared.configApiUnavailable')}>
						{error.message}
					</StatusBanner>
				) : forbidden ? (
					<StatusBanner state="warn" title={tr('llmOps.keys.hiddenTitle')}>
						{tr('llmOps.keys.hiddenBody')}
					</StatusBanner>
				) : !policy ? (
					<EmptyState
						title={tr('llmOps.keys.authDisabledTitle')}
						description={tr('llmOps.keys.authDisabledDescription')}
						action={
							<Button
								type="primary"
								icon={<KeyRound size={16} />}
								disabled={saving}
								onClick={() => setKeyDrawer('settings')}
							>
								{tr('llmOps.keys.enableApiKeyAuth')}
							</Button>
						}
					/>
				) : keys.length === 0 ? (
					<EmptyState
						title={tr('llmOps.keys.noKeysTitle')}
						description={tr('llmOps.keys.noKeysDescription')}
						action={
							<div className="button-row">
								<Tooltip
									content={
										policyReadOnly
											? fileOwnedPolicyMessage()
											: tr('llmOps.keys.disablePolicyTooltip')
									}
								>
									<Button
										danger
										icon={<X size={16} />}
										disabled={saving || policyReadOnly}
										onClick={() => setDisablePolicyOpen(true)}
									>
										{tr('llmOps.keys.disablePolicyAction')}
									</Button>
								</Tooltip>
								<Button
									type="primary"
									icon={<Plus size={16} />}
									disabled={saving}
									onClick={openNewKey}
								>
									{tr('llmOps.keys.newKey')}
								</Button>
							</div>
						}
					/>
				) : (
					<Table<VirtualApiKey>
						rowKey={item => keyValue(item)}
						dataSource={keys}
						tableLayout="fixed"
						size="middle"
						scroll={{ x: 980 }}
						pagination={false}
						columns={[
							{
								title: tr('llmOps.keys.columnName'),
								key: 'name',
								width: '12%',
								className: 'strong key-name-cell',
								render: (_, item) =>
									keyName(item) || <span className="muted">{tr('llmOps.keys.unnamedKey')}</span>
							},
							{
								title: tr('llmOps.keys.columnKey'),
								key: 'key',
								width: '27%',
								className: 'key-cell',
								render: (_, item) => <VirtualKeyValue apiKey={item} />
							},
							{
								title: tr('nav.models'),
								key: 'models',
								width: '11%',
								render: (_, item) => <AllowedModelsSummary value={item.allowedModels} />
							},
							{
								title: tr('llmOps.keys.metadata'),
								key: 'metadata',
								width: '13%',
								render: (_, item) => <MetadataSummary value={item.metadata} />
							},
							{
								title: tr('llmOps.keys.budgets'),
								key: 'budgets',
								width: '21%',
								render: (_, item) => (
									<BudgetSummary
										apiKeyName={keyName(item)}
										value={item.budgets}
										status={budgetStatus.data}
									/>
								)
							},
							{
								key: 'actions',
								width: '16%',
								align: 'right',
								onHeaderCell: () => ({ 'aria-label': tr('llmOps.shared.actionsColumnAriaLabel') }),
								render: (_, item) => (
									<div className="row-actions">
										<Tooltip content={tr('llmOps.keys.editKey')}>
											<Button
												className="table-action"
												size="small"
												aria-label={tr('llmOps.keys.editKey')}
												icon={<Pencil size={14} />}
												onClick={() => openEditKey(item, keys.indexOf(item))}
											>
												{tr('common.edit')}
											</Button>
										</Tooltip>
										<Tooltip
											content={
												hybrid && !databaseKeyId(item)
													? tr('llmOps.keys.fileOwnedKeyDeleteTooltip')
													: tr('llmOps.keys.deleteKey')
											}
										>
											<Button
												className="table-action danger"
												size="small"
												aria-label={tr('llmOps.keys.deleteKey')}
												icon={<Trash2 size={14} />}
												disabled={saving || (hybrid && !databaseKeyId(item))}
												onClick={() => setDeleteKey(item)}
											>
												{tr('common.delete')}
											</Button>
										</Tooltip>
									</div>
								)
							}
						]}
					/>
				)}
			</Panel>

			{activeEditing ? (
				<KeyEditor
					key={activeEditing.previousKey ?? 'new'}
					initial={activeEditing.key}
					config={diffConfig.data}
					databaseConfigured={Boolean(runtime.data?.config?.database)}
					modelSuggestions={modelSuggestions}
					previousKey={activeEditing.previousKey}
					help={help}
					existingKeys={keys}
					databaseBacked={
						hybrid && (!activeEditing.previousKey || Boolean(databaseKeyId(activeEditing.key)))
					}
					saving={saving}
					saveError={saveError}
					onCancel={closeKeyDrawer}
					onSave={saveKey}
				/>
			) : null}
			{deleteKey ? (
				<ConfirmDialog
					title={tr('llmOps.keys.deleteKeyTitle')}
					destructive
					confirmLabel={tr('llmOps.keys.deleteKey')}
					confirmDisabled={saving}
					onCancel={() => setDeleteKey(null)}
					onConfirm={() => {
						removeKey(deleteKey);
					}}
				>
					<p>
						{renderSlots(tr('llmOps.keys.deleteKeyBody', { key: slotToken('key') }), {
							key: <strong>{virtualKeyDeleteLabel(deleteKey)}</strong>
						})}
					</p>
				</ConfirmDialog>
			) : null}
			{createdKey ? (
				<ConfirmDialog
					title={tr('llmOps.keys.copyNewKeyTitle')}
					confirmLabel={tr('llmOps.keys.done')}
					cancelLabel={null}
					onCancel={() => {}}
					onConfirm={() => setCreatedKey(null)}
				>
					<p>{tr('llmOps.keys.copyNewKeyBody')}</p>
					<VirtualKeyValue apiKey={{ key: createdKey }} revealed />
				</ConfirmDialog>
			) : null}
			{disablePolicyOpen ? (
				<ConfirmDialog
					title={tr('llmOps.keys.disablePolicyTitle')}
					destructive
					confirmLabel={tr('llmOps.keys.disablePolicyAction')}
					confirmDisabled={saving}
					onCancel={() => setDisablePolicyOpen(false)}
					onConfirm={disablePolicy}
				>
					<p>{tr('llmOps.keys.disablePolicyBody')}</p>
				</ConfirmDialog>
			) : null}
			{advancedOpen && !unavailable ? (
				<AdvancedSettingsDrawer
					config={diffConfig.data}
					policy={policy}
					databaseBacked={hybrid && !filePolicyOwned}
					readOnly={policyReadOnly}
					keyCount={keys.length}
					help={help}
					saving={saving}
					saveError={saveError}
					onClose={closeKeyDrawer}
					onDisable={disablePolicy}
					onSave={nextPolicy => {
						if (policyReadOnly) return;
						upsertPolicy.mutate(
							{
								kind: 'llm.policy',
								id: 'apiKey',
								value: nextPolicy,
								row: policyRow
							},
							{ onSuccess: closeKeyDrawer }
						);
					}}
				/>
			) : null}
		</div>
	);
}

function AdvancedSettingsDrawer(props: {
	config?: GatewayConfig | null;
	policy?: LlmApiKeyPolicy | null;
	databaseBacked?: boolean;
	readOnly?: boolean;
	keyCount: number;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string | null;
	onClose: () => void;
	onDisable: () => void;
	onSave: (policy: Partial<LlmApiKeyPolicy>) => void;
}) {
	return (
		<Drawer
			title={props.policy ? tr('nav.settings') : tr('llmOps.keys.enableApiKeyAuth')}
			onClose={props.onClose}
			error={props.saveError}
		>
			<PolicyControls
				policy={props.policy}
				databaseBacked={props.databaseBacked}
				readOnly={props.readOnly}
				config={props.config}
				keyCount={props.keyCount}
				help={props.help}
				saving={props.saving}
				onDisable={props.onDisable}
				onSave={props.onSave}
			/>
		</Drawer>
	);
}

function PolicyControls(props: {
	config?: GatewayConfig | null;
	policy?: LlmApiKeyPolicy | null;
	databaseBacked?: boolean;
	readOnly?: boolean;
	keyCount: number;
	help: SchemaHelp;
	saving: boolean;
	onDisable: () => void;
	onSave: (policy: Partial<LlmApiKeyPolicy>) => void;
}) {
	const [mode, setMode] = useState(props.policy?.mode ?? 'optional');
	const [location, setLocation] = useState(() => authorizationLocationFrom(props.policy?.location));
	const patch: Partial<LlmApiKeyPolicy> = {
		mode,
		location: authorizationLocationToValue(location)
	};
	return (
		<div className="policy-controls api-key-policy-controls">
			<FieldGroup
				label={tr('llmOps.keys.validationMode')}
				tooltip={props.help.field<LlmApiKeyPolicy>(
					'LocalAPIKeys',
					'mode',
					tr('llmOps.keys.validationModeFallbackTooltip')
				)}
			>
				<EnumSelector
					ariaLabel={tr('llmOps.keys.validationMode')}
					value={mode}
					schema={props.help.fieldNode<LlmApiKeyPolicy>('LocalAPIKeys', 'mode')}
					labels={{
						strict: tr('llmOps.keys.modeStrict'),
						optional: tr('llmOps.keys.modeOptional'),
						permissive: tr('llmOps.keys.modePermissive')
					}}
					onChange={value => setMode(value as 'strict' | 'optional' | 'permissive')}
				/>
			</FieldGroup>
			<CredentialLocationSetting
				help={props.help}
				value={location}
				defaultDescription={
					props.help.field<LlmApiKeyPolicy>(
						'LocalAPIKeys',
						'location',
						tr('llmOps.keys.locationDefaultFallback')
					) ?? tr('llmOps.keys.locationDefaultFallback')
				}
				description={
					props.help.definition(
						'AuthorizationLocation',
						tr('llmOps.keys.locationDescriptionFallback')
					) ?? tr('llmOps.keys.locationDescriptionFallback')
				}
				onChange={setLocation}
			/>
			{props.policy && props.keyCount === 0 ? (
				<AdvancedSettingRow
					className="api-key-location-row"
					icon={<X size={17} />}
					title={tr('llmOps.keys.disablePolicyTooltip')}
					description={tr('llmOps.keys.disablePolicyDescription')}
					action={
						<Tooltip
							content={
								props.readOnly ? fileOwnedPolicyMessage() : tr('llmOps.keys.disablePolicyTooltip')
							}
						>
							<Button danger disabled={props.saving || props.readOnly} onClick={props.onDisable}>
								{tr('llmOps.keys.disable')}
							</Button>
						</Tooltip>
					}
				/>
			) : null}
			<ConfigDiffSaveActions
				config={props.config}
				resourceDiff={
					props.databaseBacked
						? () => ({
								original: props.policy ? apiKeyPolicyResourceValue(props.policy) : {},
								modified: patch
							})
						: undefined
				}
				diffTitle={
					props.policy ? tr('llmOps.keys.policyDiffTitle') : tr('llmOps.keys.enableAuthDiffTitle')
				}
				saveLabel={props.policy ? tr('llmOps.keys.savePolicy') : tr('llmOps.keys.enableApiKeyAuth')}
				saving={props.saving}
				saveDisabled={props.readOnly}
				hybridFileWriteMessage={fileOwnedPolicyMessage()}
				onSave={() => props.onSave(patch)}
				applyDiff={next => {
					Object.assign(getApiKeyPolicy(next), patch);
				}}
			/>
		</div>
	);
}

function apiKeyPolicyResourceValue(policy: LlmApiKeyPolicy) {
	const value: Partial<LlmApiKeyPolicy> = { ...policy };
	delete value.keys;
	return value;
}

type KeyFields = ReturnType<typeof keyFieldsFrom>;

// The gateway's format for `keyHash` (see APIKeyHash::parse).
function keyHashError(key: VirtualApiKey) {
	if (!('keyHash' in key) || typeof key.keyHash !== 'string' || !key.keyHash) return null;
	return /^sha256:[0-9a-fA-F]{64}$/.test(key.keyHash) ? null : tr('llmOps.keys.keyHashError');
}

// The form fields for a key, other than the key itself.
function keyFieldsFrom(key: VirtualApiKey) {
	const metadata = metadataObject(key.metadata);
	const allowedModels = key.allowedModels ?? undefined;
	return {
		name: String(metadata.name ?? ''),
		metadataValues: stringMetadata(withoutManagedMetadata(metadata)),
		modelAccess: (allowedModels === undefined
			? 'unrestricted'
			: allowedModels.length === 0
				? 'deny'
				: 'restricted') as 'unrestricted' | 'deny' | 'restricted',
		allowedModels: allowedModels ?? [],
		budgets: structuredClone(key.budgets ?? []) as VirtualApiKeyBudget[]
	};
}

function KeyEditor(props: {
	initial: VirtualApiKey;
	config?: GatewayConfig | null;
	previousKey?: string;
	help: SchemaHelp;
	existingKeys: VirtualApiKey[];
	databaseConfigured: boolean;
	modelSuggestions: string[];
	databaseBacked: boolean;
	saving: boolean;
	saveError?: string | null;
	onCancel: () => void;
	onSave: (key: VirtualApiKey, previousKey?: string, createdRawKey?: string) => void;
}) {
	const isNew = !props.previousKey;
	const initialMetadata = metadataObject(props.initial.metadata);
	const [fields, setFields] = useState(() => keyFieldsFrom(props.initial));
	const { name, metadataValues, modelAccess, allowedModels, budgets } = fields;
	const [keyMode, setKeyMode] = useState<'auto' | 'custom'>(isNew ? 'auto' : 'custom');
	const [key, setKey] = useState(isNew || !hasKeyValue(props.initial) ? '' : props.initial.key);
	const [replaceKey, setReplaceKey] = useState(false);
	const [storeRaw, setStoreRaw] = useState(!keyHashSupported);
	const [hashed, setHashed] = useState<{ key: string; hash: string } | null>(null);
	const [submitted, setSubmitted] = useState(false);
	const replacing = isNew || replaceKey;
	// The gateway generates the key when a new one is saved without a value.
	const generate = isNew && keyMode === 'auto';
	const rawKey = key;
	const hashPending = replacing && !generate && !storeRaw && hashed?.key !== rawKey;
	useEffect(() => {
		if (generate || storeRaw || !rawKey) return;
		let current = true;
		void sha256KeyHash(rawKey).then(hash => {
			if (current) setHashed({ key: rawKey, hash });
		});
		return () => {
			current = false;
		};
	}, [generate, storeRaw, rawKey]);
	const draft = JSON.stringify({
		name,
		keyMode,
		key,
		replaceKey,
		storeRaw,
		metadataValues,
		modelAccess,
		allowedModels,
		budgets
	});
	const [initialDraft] = useState(() => draft);
	const nameRequired = (isNew || budgets.length > 0) && !name.trim();
	const duplicateName = isNew ? duplicateKeyName(name, props.existingKeys) : false;
	const modelError =
		modelAccess !== 'restricted'
			? null
			: allowedModels.length === 0
				? tr('llmOps.keys.modelErrorEmpty')
				: allowedModels.includes('*') && allowedModels.length > 1
					? tr('llmOps.keys.modelErrorStarCombined')
					: allowedModels.find(pattern => {
								const firstWildcard = pattern.indexOf('*');
								return (
									pattern !== '*' &&
									firstWildcard >= 0 &&
									firstWildcard !== 0 &&
									firstWildcard !== pattern.length - 1
								);
							})
						? tr('llmOps.keys.modelErrorWildcardPosition')
						: allowedModels.some(pattern => pattern !== '*' && pattern.split('*').length > 2)
							? tr('llmOps.keys.modelErrorMultipleWildcards')
							: null;
	const budgetNames = budgets.map(budget => budget.name.trim()).filter(Boolean);
	const invalidBudgets =
		budgets.some(
			budget =>
				!budget.name.trim() ||
				(budget.window && !budget.window.rolling.trim()) ||
				!Number.isFinite(budget.limit.amount) ||
				budget.limit.amount < 0 ||
				(budget.limit.unit === 'Tokens' && !Number.isInteger(budget.limit.amount))
		) || new Set(budgetNames).size !== budgetNames.length;
	const merged = useMergedEdits(props.previousKey ? props.initial : undefined, virtualKey(), [
		'$defs',
		'LocalAPIKey'
	]);

	function virtualKey() {
		const metadata: Record<string, unknown> = {
			...metadataValues,
			...(name.trim() ? { name: name.trim() } : {})
		};
		let value: VirtualApiKey;
		if (!replacing) {
			if (initialMetadata[keyHintMetadata] !== undefined) {
				metadata[keyHintMetadata] = initialMetadata[keyHintMetadata];
			}
			value = { ...props.initial, metadata };
		} else if (generate) {
			value = { metadata } as VirtualApiKey;
		} else if (storeRaw) {
			value = { key: rawKey, metadata };
		} else {
			if (rawKey.length >= 20) {
				metadata[keyHintMetadata] = `${rawKey.slice(0, 7)}...${rawKey.slice(-4)}`;
			}
			value = { keyHash: hashed?.hash ?? '', metadata };
		}
		if (modelAccess === 'unrestricted') delete value.allowedModels;
		else value.allowedModels = modelAccess === 'deny' ? [] : allowedModels;
		if (budgets.length) value.budgets = budgets;
		else delete value.budgets;
		return value;
	}

	// Checked on the saved value, which raw edits can change.
	const hashError = keyHashError(merged.value);

	function nextVirtualKey() {
		setSubmitted(true);
		return nameRequired || modelError || invalidBudgets || hashError ? null : merged.value;
	}

	function update(patch: Partial<KeyFields>) {
		setFields(current => ({ ...current, ...patch }));
	}

	function save() {
		const virtualKey = nextVirtualKey();
		if (!virtualKey) return;
		// Only a key whose hash was saved unchanged (e.g. not edited as raw YAML)
		// is shown to the user.
		const created =
			replacing &&
			!generate &&
			!storeRaw &&
			'keyHash' in virtualKey &&
			virtualKey.keyHash === hashed?.hash
				? rawKey
				: undefined;
		props.onSave(virtualKey, props.previousKey, created);
	}

	const keyInput = (
		<Input
			value={key}
			className="masked-secret-input"
			autoComplete="off"
			autoCorrect="off"
			autoCapitalize="none"
			data-1p-ignore="true"
			data-lpignore="true"
			data-form-type="other"
			name="agw-virtual-api-key"
			spellCheck={false}
			onChange={event => setKey(event.target.value)}
			placeholder="agw_sk_..."
		/>
	);

	return (
		<Drawer
			title={props.previousKey ? tr('llmOps.keys.editTitle') : tr('llmOps.keys.createTitle')}
			onClose={props.onCancel}
			error={props.saveError}
			dirty={draft !== initialDraft}
			saving={props.saving}
			raw={{
				schemaPath: ['$defs', 'LocalAPIKey'],
				value: () => merged.value,
				// The gateway generates a key when neither `key` nor `keyHash` is set.
				validationValue: value =>
					hasKeyValue(value as VirtualApiKey) || 'keyHash' in (value as object)
						? value
						: { ...(value as object), keyHash: `sha256:${'0'.repeat(64)}` },
				// The key or its hash stays as edited here: the form only replaces
				// it when asked to.
				onChange: value => {
					const next = value as VirtualApiKey;
					setFields(keyFieldsFrom(next));
					if (replacing) setStoreRaw(hasKeyValue(next) || !keyHashSupported);
					merged.reset(value);
				}
			}}
			footer={requestClose => (
				<ConfigDiffSaveActions
					config={props.config}
					resourceDiff={
						props.databaseBacked
							? {
									original: props.previousKey ? keyResourceForDisplay(props.initial) : {},
									modified: keyResourceForDisplay(merged.value)
								}
							: undefined
					}
					diffTitle={
						props.databaseBacked
							? tr('llmOps.keys.resourceDiffTitle')
							: tr('llmOps.keys.configDiffTitle')
					}
					saveLabel={tr('llmOps.keys.saveKey')}
					saving={props.saving}
					saveDisabled={hashPending}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={() => Boolean(nextVirtualKey())}
					applyDiff={next => {
						const virtualKey = nextVirtualKey();
						if (virtualKey) {
							upsertVirtualKey(next, virtualKey, props.previousKey);
						}
					}}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />
			<Field label={tr('llmOps.keys.columnName')}>
				<Input
					value={name}
					onChange={event => update({ name: event.target.value })}
					placeholder={tr('llmOps.keys.namePlaceholder')}
				/>
			</Field>
			{submitted && hashError ? (
				<StatusBanner state="bad" title={tr('llmOps.keys.invalidKeyHashTitle')}>
					{hashError}
				</StatusBanner>
			) : null}
			{submitted && nameRequired ? (
				<StatusBanner state="bad" title={tr('llmOps.keys.nameRequiredTitle')}>
					{tr('llmOps.keys.nameRequiredBody')}
				</StatusBanner>
			) : null}
			{duplicateName ? (
				<StatusBanner state="warn" title={tr('llmOps.keys.duplicateNameTitle')}>
					{tr('llmOps.keys.duplicateNameBody')}
				</StatusBanner>
			) : null}
			{isNew ? (
				<FieldGroup
					label={tr('llmOps.keys.keyValue')}
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'key')}
				>
					<Dropdown
						ariaLabel={tr('llmOps.keys.keyValue')}
						value={keyMode}
						options={[
							{ value: 'auto', label: tr('llmOps.keys.autoGenerateKeyOption') },
							{ value: 'custom', label: tr('llmOps.keys.customKeyOption') }
						]}
						onChange={value => setKeyMode(value as 'auto' | 'custom')}
					/>
				</FieldGroup>
			) : (
				<FieldGroup
					label={tr('llmOps.keys.keyValue')}
					missing={replaceKey ? !key.trim() : undefined}
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'key')}
				>
					<div className="key-editor-value-row">
						{replaceKey ? keyInput : <VirtualKeyValue apiKey={props.initial} />}
						<Button
							className="table-action"
							icon={replaceKey ? <X size={14} /> : <Pencil size={14} />}
							onClick={() => setReplaceKey(current => !current)}
						>
							{replaceKey ? tr('llmOps.keys.keepExisting') : tr('common.edit')}
						</Button>
					</div>
				</FieldGroup>
			)}
			{isNew && keyMode === 'custom' ? (
				<Field
					label={tr('llmOps.keys.keyValue')}
					missing={!key.trim()}
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'key')}
				>
					{keyInput}
				</Field>
			) : null}
			{replacing && !generate ? (
				<Checkbox
					className="config-option-row"
					checked={storeRaw}
					disabled={!keyHashSupported}
					onChange={event => setStoreRaw(event.target.checked)}
				>
					<strong>{tr('llmOps.keys.storeRawKey')}</strong>
					<small>
						{keyHashSupported
							? tr('llmOps.keys.storeRawKeyHashHint')
							: tr('llmOps.keys.storeRawKeyHttpHint')}
					</small>
				</Checkbox>
			) : null}
			<CollapsiblePolicySection
				icon={<CircleDollarSign size={17} />}
				title={tr('llmOps.keys.budgets')}
				description={tr('llmOps.keys.budgetsDescription')}
				summary={
					submitted && invalidBudgets ? (
						<Tag color="error">{tr('llmOps.keys.invalidTag')}</Tag>
					) : budgets.length ? (
						tr('llmOps.keys.budgetCount', { count: budgets.length })
					) : (
						tr('common.none')
					)
				}
			>
				{!props.databaseConfigured ? (
					<StatusBanner state="warn" title={tr('llmOps.keys.databaseRequiredTitle')}>
						{renderSlots(tr('llmOps.keys.databaseRequiredBody', { config: slotToken('config') }), {
							config: <code>config.database</code>
						})}
					</StatusBanner>
				) : null}
				<BudgetEditor
					budgets={budgets}
					apiKeyName={keyName(props.initial)}
					onChange={value => update({ budgets: value })}
				/>
				{submitted && invalidBudgets ? (
					<StatusBanner state="bad" title={tr('llmOps.keys.invalidBudgetsTitle')}>
						{tr('llmOps.keys.invalidBudgetsBody')}
					</StatusBanner>
				) : null}
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<Bot size={17} />}
				title={tr('llmOps.keys.modelAccess')}
				description={tr('llmOps.keys.modelAccessDescription')}
				summary={
					submitted && modelError ? (
						<Tag color="error">{tr('llmOps.keys.invalidTag')}</Tag>
					) : modelAccess === 'unrestricted' ? (
						tr('llmOps.keys.accessModeUnrestricted')
					) : modelAccess === 'deny' ? (
						<Tag color="error">{tr('llmOps.keys.accessModeDeny')}</Tag>
					) : (
						tr('llmOps.keys.patternCount', { count: allowedModels.length })
					)
				}
			>
				<FieldGroup
					label={tr('llmOps.keys.accessMode')}
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'allowedModels')}
					hint={
						modelAccess === 'unrestricted'
							? tr('llmOps.keys.accessModeUnrestrictedHint')
							: modelAccess === 'restricted'
								? tr('llmOps.keys.accessModeRestrictedHint')
								: tr('llmOps.keys.accessModeDenyHint')
					}
				>
					<SegmentedControl
						ariaLabel={tr('llmOps.keys.modelAccess')}
						value={modelAccess}
						options={[
							{ value: 'unrestricted', label: tr('llmOps.keys.accessModeUnrestricted') },
							{ value: 'restricted', label: tr('llmOps.keys.accessModeRestricted') },
							{ value: 'deny', label: tr('llmOps.keys.accessModeDeny') }
						]}
						onChange={value => update({ modelAccess: value })}
					/>
				</FieldGroup>
				{modelAccess === 'restricted' ? (
					<ListEditor
						label={tr('llmOps.keys.allowedModelPatterns')}
						tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'allowedModels')}
						values={allowedModels}
						onChange={value => update({ allowedModels: value })}
						placeholder={tr('llmOps.keys.allowedModelPatternsPlaceholder')}
						emptyText={tr('llmOps.keys.allowedModelPatternsEmpty')}
						suggestions={props.modelSuggestions}
					/>
				) : null}
				{submitted && modelError ? (
					<StatusBanner state="bad" title={tr('llmOps.keys.invalidModelAccessTitle')}>
						{modelError}
					</StatusBanner>
				) : null}
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<Tags size={17} />}
				title={tr('llmOps.keys.metadata')}
				description={tr('llmOps.keys.metadataDescription')}
				summary={
					Object.keys(metadataValues).length
						? tr('llmOps.keys.entryCount', { count: Object.keys(metadataValues).length })
						: tr('common.none')
				}
			>
				<KeyValueEditor
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'metadata')}
					values={metadataValues}
					quickKeys={['user', 'group']}
					keyPlaceholder="owner"
					valuePlaceholder="platform"
					onChange={value => update({ metadataValues: value })}
				/>
			</CollapsiblePolicySection>
		</Drawer>
	);
}

function BudgetEditor(props: {
	budgets: VirtualApiKeyBudget[];
	apiKeyName: string;
	onChange: (budgets: VirtualApiKeyBudget[]) => void;
}) {
	const [editingIndex, setEditingIndex] = useState<number | null>(null);
	const status = useBudgetStatus({ enabled: props.budgets.length > 0 });
	const rows = useRowKeys(props.budgets.length);

	function addBudget() {
		props.onChange([
			...props.budgets,
			{
				name: '',
				limit: { unit: 'USD', amount: 0 },
				window: { rolling: '30d' },
				onBudgetExceeded: 'Audit'
			}
		]);
		setEditingIndex(props.budgets.length);
	}

	function updateBudget(index: number, value: VirtualApiKeyBudget) {
		props.onChange(
			props.budgets.map((budget, budgetIndex) => (budgetIndex === index ? value : budget))
		);
	}

	function removeBudget(index: number) {
		rows.remove(index);
		props.onChange(props.budgets.filter((_, budgetIndex) => budgetIndex !== index));
		setEditingIndex(current =>
			current === null || current === index ? null : current > index ? current - 1 : current
		);
	}

	return (
		<div className="api-key-budget-editor">
			{props.budgets.length === 0 ? (
				<div className="empty-inline">{tr('llmOps.keys.budgetsEmpty')}</div>
			) : (
				<div className="api-key-budget-list">
					{props.budgets.map((budget, index) => {
						const editing = editingIndex === index;
						const live = status.data?.budgets.find(
							item => item.apiKeyName === props.apiKeyName && item.name === budget.name.trim()
						);
						return (
							<article className="api-key-budget-card" key={rows.keys[index]}>
								<header className="api-key-budget-card-header">
									<div className="api-key-budget-card-title">
										<strong>{budget.name.trim() || tr('llmOps.keys.budgetUntitled')}</strong>
										{live?.usage.exceeded ? (
											<Tag color="error">{tr('llmOps.keys.budgetExceededTag')}</Tag>
										) : null}
									</div>
									<div className="button-row compact">
										<Button
											className="table-action"
											size="small"
											icon={editing ? <Check size={14} /> : <Pencil size={14} />}
											onClick={() => setEditingIndex(editing ? null : index)}
										>
											{editing ? tr('llmOps.keys.done') : tr('common.edit')}
										</Button>
										<Button
											className="table-action danger"
											size="small"
											aria-label={tr('llmOps.keys.budgetRemoveAriaLabel', { index: index + 1 })}
											icon={<Trash2 size={14} />}
											onClick={() => removeBudget(index)}
										>
											{tr('common.remove')}
										</Button>
									</div>
								</header>
								{editing ? (
									<div className="api-key-budget-form">
										<Field
											label={tr('llmOps.keys.columnName')}
											hint={tr('llmOps.keys.budgetNameHint')}
										>
											<Input
												value={budget.name}
												onChange={event =>
													updateBudget(index, { ...budget, name: event.target.value })
												}
												placeholder="monthly-spend"
											/>
										</Field>
										<Field
											label={tr('llmOps.keys.budgetRollingWindow')}
											hint={tr('llmOps.keys.budgetRollingWindowHint')}
										>
											<Input
												value={budget.window?.rolling ?? ''}
												onChange={event =>
													updateBudget(index, {
														...budget,
														window: event.target.value.trim()
															? { rolling: event.target.value }
															: undefined
													})
												}
												placeholder="30d"
											/>
										</Field>
										<Field label={tr('llmOps.keys.budgetLimitAmount')}>
											<InputNumber
												style={{ width: '100%' }}
												min={0}
												step={budget.limit.unit === 'USD' ? 0.01 : 1}
												aria-label={tr('llmOps.keys.budgetAmountAriaLabel', { index: index + 1 })}
												value={Number.isFinite(budget.limit.amount) ? budget.limit.amount : null}
												onChange={value =>
													updateBudget(index, {
														...budget,
														limit: { ...budget.limit, amount: value ?? Number.NaN }
													})
												}
											/>
										</Field>
										<FieldGroup label={tr('llmOps.keys.budgetLimitUnit')}>
											<SegmentedControl
												ariaLabel={tr('llmOps.keys.budgetUnitAriaLabel', { index: index + 1 })}
												value={budget.limit.unit}
												options={[
													{ value: 'USD', label: tr('llmOps.keys.budgetUnitUsd') },
													{ value: 'Tokens', label: tr('llmOps.shared.tokens') }
												]}
												onChange={unit =>
													updateBudget(index, {
														...budget,
														limit: { ...budget.limit, unit }
													})
												}
											/>
										</FieldGroup>
										<FieldGroup
											label={tr('llmOps.keys.budgetWhenLimitReached')}
											className="api-key-budget-form-wide"
										>
											<SegmentedControl
												ariaLabel={tr('llmOps.keys.budgetEnforcementAriaLabel', {
													index: index + 1
												})}
												value={budget.onBudgetExceeded}
												options={[
													{
														value: 'Block',
														label: tr('llmOps.keys.budgetEnforcementBlock'),
														description: tr('llmOps.keys.budgetEnforcementBlockDescription')
													},
													{
														value: 'Audit',
														label: tr('llmOps.keys.budgetEnforcementAudit'),
														description: tr('llmOps.keys.budgetEnforcementAuditDescription')
													}
												]}
												onChange={onBudgetExceeded =>
													updateBudget(index, { ...budget, onBudgetExceeded })
												}
											/>
										</FieldGroup>
									</div>
								) : (
									<BudgetUsage
										budget={budget}
										live={live}
										loading={status.isLoading}
										unavailable={Boolean(status.error)}
									/>
								)}
							</article>
						);
					})}
				</div>
			)}
			<div className="button-row">
				<Button size="small" icon={<Plus size={15} />} onClick={addBudget}>
					{tr('llmOps.keys.addBudget')}
				</Button>
			</div>
		</div>
	);
}

function BudgetUsage(props: {
	budget: VirtualApiKeyBudget;
	live?: BudgetStatus;
	loading: boolean;
	unavailable: boolean;
}) {
	const { budget, live } = props;
	if (props.loading) {
		return <div className="api-key-budget-usage muted">{tr('llmOps.keys.budgetUsageLoading')}</div>;
	}
	if (props.unavailable) {
		return (
			<div className="api-key-budget-usage muted">{tr('llmOps.keys.budgetUsageUnavailable')}</div>
		);
	}
	const { used, fraction, level } = budgetProgress(budget, live);
	const percent = Math.round(fraction * 100);
	return (
		<div className="api-key-budget-usage">
			<div className="api-key-budget-usage-row">
				<span>
					{renderSlots(
						tr('llmOps.keys.budgetUsageUsedOf', {
							used: slotToken('used'),
							limit: slotToken('limit')
						}),
						{
							used: <strong>{budgetAmountLabel(used, budget.limit.unit)}</strong>,
							limit: budgetAmountLabel(budget.limit.amount, budget.limit.unit)
						}
					)}
				</span>
				<span>
					{live
						? live.window.end === null
							? tr('llmOps.keys.budgetLiveNeverResets', { percent })
							: tr('llmOps.keys.budgetLiveResets', {
									percent,
									time: formatRelativeTime(new Date(live.window.end).toISOString())
								})
						: budget.window
							? tr('llmOps.keys.budgetNoUsageRolling', { window: budget.window.rolling })
							: tr('llmOps.keys.budgetNoUsageNeverResets')}
				</span>
			</div>
			<div className="api-key-budget-meter">
				<div className={level} style={{ width: `${fraction * 100}%` }} />
			</div>
		</div>
	);
}

function budgetProgress(budget: VirtualApiKeyBudget, live?: BudgetStatus) {
	const used = live ? Number(live.usage.used) : 0;
	const limit =
		Number.isFinite(budget.limit.amount) && budget.limit.amount > 0 ? budget.limit.amount : 0;
	const fraction = limit > 0 ? Math.min(used / limit, 1) : 0;
	const exceeded = Boolean(live?.usage.exceeded) || (limit > 0 && used >= limit);
	return { used, fraction, level: exceeded ? 'bad' : fraction >= 0.8 ? 'warn' : '' };
}

function budgetAmountLabel(amount: number, unit: VirtualApiKeyBudget['limit']['unit']) {
	if (!Number.isFinite(amount)) {
		return unit === 'USD' ? '$0' : tr('llmOps.keys.tokenAmount', { amount: '0' });
	}
	return unit === 'USD'
		? `$${amount.toLocaleString(undefined, { maximumFractionDigits: 9 })}`
		: tr('llmOps.keys.tokenAmount', { amount: formatNumber(amount) });
}

function newVirtualKey(): VirtualApiKey {
	return {
		key: '',
		metadata: { name: '' }
	};
}

async function sha256KeyHash(value: string) {
	const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(value));
	return `sha256:${Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('')}`;
}

function modeLabel(mode: string) {
	if (mode === 'strict') return tr('llmOps.keys.modeStrict');
	if (mode === 'optional') return tr('llmOps.keys.modeOptional');
	if (mode === 'permissive') return tr('llmOps.keys.modePermissive');
	return mode;
}

function keyName(key: VirtualApiKey) {
	const metadata = metadataObject(key.metadata);
	return typeof metadata.name === 'string' ? metadata.name : '';
}

function virtualKeyDeleteLabel(key: VirtualApiKey) {
	const name = keyName(key).trim();
	return name || keyDisplay(key);
}

function duplicateKeyName(name: string, keys: VirtualApiKey[]) {
	const normalized = normalizeKeyName(name);
	if (!normalized) return false;
	return keys.some(key => normalizeKeyName(keyName(key)) === normalized);
}

function normalizeKeyName(name: string) {
	return name.trim().toLowerCase();
}

function keyId(key: VirtualApiKey) {
	const metadata = metadataObject(key.metadata);
	const id = metadata[apiKeyIdMetadata];
	return typeof id === 'string' && id.trim() ? id.trim() : '';
}

function keyResourceForDisplay(key: VirtualApiKey) {
	const value = structuredClone(key);
	if (value.metadata && typeof value.metadata === 'object') {
		value.metadata = withoutServerMetadata(metadataObject(value.metadata));
	}
	return value;
}

function virtualKeyUrlRef(key: VirtualApiKey, index: number) {
	const id = keyId(key);
	if (id) return `id:${id}`;
	const name = keyName(key).trim();
	return name ? `name:${name}` : `index:${index}`;
}

function linkedVirtualKey(value: string | null, keys: VirtualApiKey[]) {
	if (!value || value === 'new' || value === 'settings') return null;
	if (value.startsWith('id:')) {
		const id = value.slice('id:'.length);
		return keys.find(key => keyId(key) === id) ?? null;
	}
	if (value.startsWith('name:')) {
		const name = value.slice('name:'.length);
		return keys.find(key => keyName(key) === name) ?? null;
	}
	if (value.startsWith('index:')) {
		const index = Number(value.slice('index:'.length));
		return Number.isInteger(index) ? (keys[index] ?? null) : null;
	}
	return null;
}

function VirtualKeyValue(props: { apiKey: VirtualApiKey; revealed?: boolean }) {
	const [shown, setShown] = useState(props.revealed ?? false);
	if (!hasKeyValue(props.apiKey)) {
		return (
			<div className="virtual-key-value">
				<code>{keyDisplay(props.apiKey)}</code>
				<Tooltip content={tr('llmOps.keys.hashedTooltip')}>
					<Tag>{tr('llmOps.keys.hashedTag')}</Tag>
				</Tooltip>
			</div>
		);
	}
	const value = props.apiKey.key;
	return (
		<div className="virtual-key-value">
			<code>{shown ? value : keyDisplay(props.apiKey)}</code>
			<div className="virtual-key-value-actions">
				<Tooltip content={shown ? tr('llmOps.keys.hideFullKey') : tr('llmOps.keys.showFullKey')}>
					<Button
						className="table-action"
						aria-label={shown ? tr('llmOps.keys.hideFullKey') : tr('llmOps.keys.showFullKey')}
						icon={shown ? <EyeOff size={14} /> : <Eye size={14} />}
						onClick={() => setShown(current => !current)}
					>
						{shown ? tr('llmOps.keys.hide') : tr('llmOps.keys.show')}
					</Button>
				</Tooltip>
				<CopyButton value={value} layout="key" />
			</div>
		</div>
	);
}

function AllowedModelsSummary(props: { value?: string[] | null }) {
	if (props.value == null)
		return <span className="muted">{tr('llmOps.keys.accessModeUnrestrictedTag')}</span>;
	if (props.value.length === 0)
		return <Tag color="error">{tr('llmOps.keys.accessModeDenyTag')}</Tag>;
	if (props.value.length === 1) {
		return <Tag>{props.value[0] === '*' ? tr('llmOps.keys.allModelsTag') : props.value[0]}</Tag>;
	}
	return <Tag>{tr('llmOps.keys.patternCount', { count: props.value.length })}</Tag>;
}

function BudgetSummary(props: {
	apiKeyName: string;
	value?: VirtualApiKeyBudget[];
	status?: BudgetStatusResponse;
}) {
	const budgets = props.value ?? [];
	if (!budgets.length) return <span className="muted">—</span>;
	const keys = contentKeys(budgets.map(budget => budget.name));
	return (
		<div className="key-budget-summary">
			{budgets.map((budget, index) => {
				const live = props.status?.budgets.find(
					item => item.apiKeyName === props.apiKeyName && item.name === budget.name
				);
				const { used, fraction, level } = budgetProgress(budget, live);
				const usedLabel = budgetAmountLabel(used, budget.limit.unit);
				const limitLabel = budgetAmountLabel(budget.limit.amount, budget.limit.unit);
				return (
					<Tooltip
						key={keys[index]}
						content={
							budget.window
								? tr('llmOps.keys.budgetSummaryRolling', {
										used: usedLabel,
										limit: limitLabel,
										window: budget.window.rolling
									})
								: tr('llmOps.keys.budgetSummaryTotal', {
										used: usedLabel,
										limit: limitLabel
									})
						}
					>
						<div className="key-budget-summary-row">
							<span className="key-budget-summary-name">{budget.name}</span>
							<div className="api-key-budget-meter">
								<div className={level} style={{ width: `${fraction * 100}%` }} />
							</div>
							<span className="key-budget-summary-pct">{Math.round(fraction * 100)}%</span>
						</div>
					</Tooltip>
				);
			})}
		</div>
	);
}

function MetadataSummary(props: { value: unknown }) {
	const metadata = withoutManagedMetadata(metadataObject(props.value));
	const entries = Object.entries(metadata);
	if (!entries.length) return <span className="muted">—</span>;
	return (
		<div className="metadata-summary">
			{entries.slice(0, 3).map(([key, value]) => (
				<Tag key={key}>
					{key}: {String(value)}
				</Tag>
			))}
			{entries.length > 3 ? <span className="muted">+{entries.length - 3}</span> : null}
		</div>
	);
}

function metadataObject(value: unknown): Record<string, unknown> {
	return value && typeof value === 'object' && !Array.isArray(value)
		? (value as Record<string, unknown>)
		: {};
}

function withoutManagedMetadata(value: Record<string, unknown>) {
	const next = withoutServerMetadata(value);
	delete next.name;
	delete next[keyHintMetadata];
	return next;
}

function withoutServerMetadata(value: Record<string, unknown>) {
	return Object.fromEntries(
		Object.entries(value).filter(
			([key]) => key === keyHintMetadata || !key.startsWith(managedMetadataPrefix)
		)
	);
}

// The metadata the key/value editor can show. Other values are kept as they are
// by the merge on save.
function stringMetadata(value: Record<string, unknown>) {
	return Object.fromEntries(
		Object.entries(value).filter((entry): entry is [string, string] => typeof entry[1] === 'string')
	);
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
