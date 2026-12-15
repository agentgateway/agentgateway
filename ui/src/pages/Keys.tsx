import { Button, Checkbox, Input, InputNumber, Table, Tag } from 'antd';
import {
	Bot,
	Check,
	CircleDollarSign,
	Eye,
	EyeOff,
	KeyRound,
	LockKeyhole,
	Pencil,
	Plus,
	Search,
	ShieldCheck,
	SlidersHorizontal,
	Tags,
	Trash2,
	TriangleAlert,
	X
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import type { BudgetStatus, BudgetStatusResponse } from '@/api/budgetsApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import { LostFieldsWarning, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { FlowBanner, NextSteps } from '@/components/NextSteps';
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
	ReasonButton,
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

const fileOwnedPolicyMessage =
	'This API key policy is file-owned and cannot be modified in hybrid mode.';
const managedMetadataPrefix = 'agentgateway.dev/';
const apiKeyIdMetadata = 'agentgateway.dev/id';
const keyHashSupported = Boolean(globalThis.crypto?.subtle);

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
	const [search, setSearch] = useState('');
	const query = normalizeKeyName(search);
	const filteredKeys = query
		? keys.filter(key => normalizeKeyName(keyName(key)).includes(query))
		: keys;
	const policyResource = policyQuery.data?.resources.find(resource => resource.id === 'apiKey');
	const isLoading = runtime.isLoading || keyQuery.isLoading || policyQuery.isLoading;
	const error = runtime.error ?? keyQuery.error ?? policyQuery.error;
	const policyHidden = policyQuery.forbidden;
	const upsertResource = useUpsertConfigResource();
	const upsertPolicy = useUpsertPolicyResource();
	const deleteResource = useDeleteConfigResource();
	const budgetStatus = useBudgetStatus({
		enabled: keys.some(key => key.budgets?.length)
	});
	const help = useSchemaHelp();
	const policy = policyHidden ? null : ((policyResource?.value ?? null) as LlmApiKeyPolicy | null);
	const showKeys = policyHidden || Boolean(policy);
	const filePolicyOwned = policyResource?.source === 'file';
	const policyReadOnly = hybrid && filePolicyOwned;
	const [editing, setEditing] = useState<{
		previousKey?: string;
		key: VirtualApiKey;
	} | null>(null);
	const [deleteKey, setDeleteKey] = useState<VirtualApiKey | null>(null);
	const [createdKey, setCreatedKey] = useState<string | null>(null);
	// The next steps wait until the key dialog closes, so leaving can't lose the key.
	const [keyCreated, setKeyCreated] = useState(false);
	// A replaced key value on an edit shows the same dialog, but not the next steps.
	const [createdKeyIsNew, setCreatedKeyIsNew] = useState(false);
	const [disablePolicyOpen, setDisablePolicyOpen] = useState(false);
	const [keyDrawer, setKeyDrawer] = useStickyQueryParam('key');
	const linkedKey = linkedVirtualKey(keyDrawer, keys);
	const activeEditing =
		editing ??
		(keyDrawer === 'new' && showKeys
			? { key: newVirtualKey() }
			: linkedKey
				? { previousKey: keyValue(linkedKey), key: structuredClone(linkedKey) }
				: null);
	// A new key needs API key auth, so `key=new` opens its settings until auth is on.
	const advancedOpen =
		!policyHidden && (keyDrawer === 'settings' || (keyDrawer === 'new' && !policy));
	const saving = upsertResource.isPending || upsertPolicy.isPending || deleteResource.isPending;
	// Any other drawer or dialog replaces the Key created banner.
	if (keyCreated && (keyDrawer || deleteKey)) setKeyCreated(false);
	const saveError =
		upsertResource.error?.message ??
		upsertPolicy.error?.message ??
		deleteResource.error?.message ??
		null;
	const unavailable = isLoading || Boolean(error) || keyQuery.forbidden;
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
		advancedOpen || (!policyHidden && disablePolicyOpen) ? 'apiKey' : undefined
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
					setSearch('');
					closeKeyDrawer();
					// A key generated by the gateway is returned once, alongside its hash.
					const saved = response.resources[0]?.value as VirtualApiKey | undefined;
					const generated =
						saved && hasKeyValue(saved) && 'keyHash' in saved ? saved.key : undefined;
					const created = createdRawKey ?? generated;
					if (created) {
						setCreatedKey(created);
						setCreatedKeyIsNew(!previousKey);
					} else if (!previousKey) setKeyCreated(true);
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
		setKeyCreated(false);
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
			upsertPolicy.reset();
		};
		deleteResource.mutate({ kind: 'llm.policy', id: 'apiKey', row: policyRow }, { onSuccess });
	}

	return (
		<div className="page-stack">
			<PageHeader
				title="Virtual API Keys"
				description="Manage caller access to models and set spending limits."
				actions={
					<div className="button-row">
						{policy && !unavailable ? (
							policy.mode === 'strict' ? (
								<span className="key-validation">
									<ShieldCheck size={16} />
									Strict validation
								</span>
							) : (
								<Tooltip focusable content="Use strict mode when keys should be mandatory.">
									<span className="key-validation warn">
										<TriangleAlert size={16} />
										{modeLabel(policy.mode ?? 'optional')} validation
									</span>
								</Tooltip>
							)
						) : null}
						{showKeys ? (
							<>
								{!policyHidden ? (
									<Button
										icon={<SlidersHorizontal size={16} />}
										disabled={unavailable || saving}
										onClick={() => setKeyDrawer('settings')}
									>
										Settings
									</Button>
								) : null}
								{keys.length > 0 ? (
									<Button
										type="primary"
										icon={<Plus size={16} />}
										disabled={unavailable || saving}
										onClick={openNewKey}
									>
										New key
									</Button>
								) : null}
							</>
						) : null}
					</div>
				}
			/>

			{saveError && !activeEditing && !advancedOpen ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}
			{keyCreated && !keyEditorOpen ? (
				<NextSteps
					title="Key created"
					steps={['playground', 'clientSetup']}
					docs="documentation/configuration/security/authentication/apikey-authn/"
				/>
			) : (
				<FlowBanner />
			)}

			<Panel>
				{!unavailable && showKeys && keys.length > 0 ? (
					<div className="key-toolbar">
						<strong>
							{query ? `${filteredKeys.length} of ` : ''}
							{keys.length} {keys.length === 1 ? 'key' : 'keys'}
						</strong>
						<Input
							allowClear
							prefix={<Search size={16} />}
							placeholder="Search by name"
							aria-label="Search by name"
							value={search}
							onChange={event => setSearch(event.target.value)}
						/>
					</div>
				) : null}
				{isLoading ? (
					<StatusBanner state="loading" title="Loading keys" />
				) : error ? (
					<StatusBanner state="bad" title="Configuration API unavailable">
						{error.message}
					</StatusBanner>
				) : keyQuery.forbidden ? (
					<StatusBanner state="warn" title="Keys are hidden">
						Your access does not include viewing virtual API keys.
					</StatusBanner>
				) : !showKeys ? (
					<div className="key-empty">
						<KeyRound size={24} />
						<EmptyState
							title="API key authentication is disabled"
							description="Enable API key authentication before provisioning virtual keys."
							action={
								<Button
									type="primary"
									icon={<KeyRound size={16} />}
									disabled={saving}
									onClick={() => setKeyDrawer('settings')}
								>
									Enable API key auth
								</Button>
							}
						/>
					</div>
				) : keys.length === 0 ? (
					<div className="key-empty">
						<KeyRound size={24} />
						<EmptyState
							title="No virtual API keys"
							description="Create a key so callers can authenticate without exposing provider credentials."
							action={
								<div className="button-row">
									{!policyHidden ? (
										<Tooltip
											content={policyReadOnly ? fileOwnedPolicyMessage : 'Disable API key policy'}
										>
											<Button
												danger
												icon={<X size={16} />}
												disabled={saving || policyReadOnly}
												onClick={() => setDisablePolicyOpen(true)}
											>
												Disable API Key Policy
											</Button>
										</Tooltip>
									) : null}
									<Button
										type="primary"
										icon={<Plus size={16} />}
										disabled={saving}
										onClick={openNewKey}
									>
										New key
									</Button>
								</div>
							}
						/>
					</div>
				) : (
					<Table<VirtualApiKey>
						rowKey={item => keyValue(item)}
						dataSource={filteredKeys}
						locale={{ emptyText: 'No keys match your search' }}
						tableLayout="fixed"
						size="middle"
						scroll={{ x: 980 }}
						pagination={false}
						columns={[
							{
								title: 'API key',
								key: 'key',
								width: '28%',
								className: 'key-cell',
								render: (_, item) => (
									<>
										<strong>{keyName(item) || <span className="muted">Unnamed key</span>}</strong>
										<VirtualKeyValue apiKey={item} compact />
									</>
								)
							},
							{
								title: 'Model access',
								key: 'models',
								width: '18%',
								render: (_, item) => <AllowedModelsSummary value={item.allowedModels} />
							},
							{
								title: 'Metadata',
								key: 'metadata',
								width: '18%',
								render: (_, item) => <MetadataSummary value={item.metadata} />
							},
							{
								title: 'Budget usage',
								key: 'budgets',
								width: '25%',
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
								width: '11%',
								align: 'right',
								onHeaderCell: () => ({ 'aria-label': 'Actions' }),
								render: (_, item) => (
									<div className="row-actions">
										<Tooltip content="Edit key">
											<Button
												type="text"
												size="small"
												aria-label="Edit key"
												icon={<Pencil size={14} />}
												onClick={() => openEditKey(item, keys.indexOf(item))}
											/>
										</Tooltip>
										<Tooltip
											content={
												hybrid && !databaseKeyId(item)
													? 'File-owned keys cannot be deleted here'
													: 'Delete key'
											}
										>
											<Button
												type="text"
												danger
												size="small"
												aria-label="Delete key"
												icon={<Trash2 size={14} />}
												disabled={saving || (hybrid && !databaseKeyId(item))}
												onClick={() => setDeleteKey(item)}
											/>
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
					title="Delete virtual API key?"
					destructive
					confirmLabel="Delete key"
					confirmDisabled={saving}
					onCancel={() => setDeleteKey(null)}
					onConfirm={() => {
						removeKey(deleteKey);
					}}
				>
					<p>
						Delete <strong>{virtualKeyDeleteLabel(deleteKey)}</strong>? This cannot be undone.
					</p>
				</ConfirmDialog>
			) : null}
			{createdKey ? (
				<ConfirmDialog
					title="Copy your new API key"
					confirmLabel="Done"
					cancelLabel={null}
					onCancel={() => {}}
					onConfirm={() => {
						setCreatedKey(null);
						setKeyCreated(createdKeyIsNew);
					}}
				>
					<p>This key will not be shown again. Copy it now.</p>
					<VirtualKeyValue apiKey={{ key: createdKey }} revealed />
				</ConfirmDialog>
			) : null}
			{!policyHidden && disablePolicyOpen ? (
				<ConfirmDialog
					title="Disable API key policy?"
					destructive
					confirmLabel="Disable API Key Policy"
					confirmDisabled={saving}
					onCancel={() => setDisablePolicyOpen(false)}
					onConfirm={disablePolicy}
				>
					<p>
						Disable virtual API key validation? Requests will no longer be validated against virtual
						API keys.
					</p>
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
					// From `key=new`, stay busy until the saved policy loads and the key form opens.
					saving={
						saving ||
						(upsertPolicy.isSuccess && keyDrawer === 'new' && !policy && !policyQuery.isError)
					}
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
							{
								// From `key=new`, the key form opens once the policy loads.
								onSuccess: () => {
									if (keyDrawer !== 'new') closeKeyDrawer();
								}
							}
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
	const [mode, setMode] = useState(props.policy?.mode ?? 'optional');
	const [location, setLocation] = useState(() => authorizationLocationFrom(props.policy?.location));
	const patch: Partial<LlmApiKeyPolicy> = {
		mode,
		location: authorizationLocationToValue(location)
	};
	return (
		<Drawer
			title={props.policy ? 'Settings' : 'Enable API key auth'}
			onClose={props.onClose}
			error={props.saveError}
			footer={requestClose => (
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
					diffTitle={props.policy ? 'API key policy config diff' : 'Enable API key authentication'}
					saveLabel={props.policy ? 'Save policy' : 'Enable API key auth'}
					saving={props.saving}
					saveDisabled={props.readOnly}
					hybridFileWriteMessage={fileOwnedPolicyMessage}
					onCancel={requestClose}
					onSave={() => props.onSave(patch)}
					applyDiff={next => {
						Object.assign(getApiKeyPolicy(next), patch);
					}}
				/>
			)}
		>
			<PolicyControls
				policy={props.policy}
				readOnly={props.readOnly}
				keyCount={props.keyCount}
				help={props.help}
				saving={props.saving}
				mode={mode}
				location={location}
				onModeChange={setMode}
				onLocationChange={setLocation}
				onDisable={props.onDisable}
			/>
		</Drawer>
	);
}

function PolicyControls(props: {
	policy?: LlmApiKeyPolicy | null;
	readOnly?: boolean;
	keyCount: number;
	help: SchemaHelp;
	saving: boolean;
	mode: NonNullable<LlmApiKeyPolicy['mode']>;
	location: ReturnType<typeof authorizationLocationFrom>;
	onModeChange: (mode: NonNullable<LlmApiKeyPolicy['mode']>) => void;
	onLocationChange: (location: ReturnType<typeof authorizationLocationFrom>) => void;
	onDisable: () => void;
}) {
	return (
		<div className="policy-controls api-key-policy-controls">
			<FieldGroup
				label="Validation mode"
				tooltip={props.help.field<LlmApiKeyPolicy>(
					'LocalAPIKeys',
					'mode',
					'Controls whether incoming requests must present a configured virtual API key.'
				)}
			>
				<EnumSelector
					ariaLabel="Validation mode"
					value={props.mode}
					schema={props.help.fieldNode<LlmApiKeyPolicy>('LocalAPIKeys', 'mode')}
					labels={{ strict: 'Strict', optional: 'Optional', permissive: 'Permissive' }}
					onChange={value => props.onModeChange(value as 'strict' | 'optional' | 'permissive')}
				/>
			</FieldGroup>
			<CredentialLocationSetting
				help={props.help}
				value={props.location}
				defaultDescription={
					props.help.field<LlmApiKeyPolicy>(
						'LocalAPIKeys',
						'location',
						'By default, callers send Authorization: Bearer key.'
					) ?? 'By default, callers send Authorization: Bearer key.'
				}
				description={
					props.help.definition(
						'AuthorizationLocation',
						'Customize where virtual API keys are read from the request.'
					) ?? 'Customize where virtual API keys are read from the request.'
				}
				onChange={props.onLocationChange}
			/>
			{props.policy && props.keyCount === 0 ? (
				<AdvancedSettingRow
					className="api-key-location-row"
					icon={<X size={17} />}
					title="Disable API key policy"
					description="Remove the API key policy entirely. Requests will not be validated against virtual API keys."
					action={
						<ReasonButton
							danger
							disabled={props.saving || props.readOnly}
							reason={props.readOnly ? fileOwnedPolicyMessage : undefined}
							tooltip="Disable API key policy"
							onClick={props.onDisable}
						>
							Disable
						</ReasonButton>
					}
				/>
			) : null}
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
	return /^sha256:[0-9a-fA-F]{64}$/.test(key.keyHash)
		? null
		: 'Use sha256: followed by the 64 hex digit SHA-256 of the key.';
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
				? 'Add at least one model pattern or select Deny all.'
				: allowedModels.includes('*') && allowedModels.length > 1
					? "'*' cannot be combined with other model patterns."
					: allowedModels.find(pattern => {
								const firstWildcard = pattern.indexOf('*');
								return (
									pattern !== '*' &&
									firstWildcard >= 0 &&
									firstWildcard !== 0 &&
									firstWildcard !== pattern.length - 1
								);
							})
						? 'Wildcards are only supported at the beginning or end of a pattern.'
						: allowedModels.some(pattern => pattern !== '*' && pattern.split('*').length > 2)
							? 'A model pattern can contain at most one wildcard.'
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
			title={props.previousKey ? 'Edit virtual key' : 'Create virtual key'}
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
						props.databaseBacked ? 'Virtual API key resource diff' : 'Virtual API key config diff'
					}
					saveLabel="Save key"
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
			<Field label="Name">
				<Input
					value={name}
					onChange={event => update({ name: event.target.value })}
					placeholder="Platform team"
				/>
			</Field>
			{submitted && hashError ? (
				<StatusBanner state="bad" title="Invalid key hash">
					{hashError}
				</StatusBanner>
			) : null}
			{submitted && nameRequired ? (
				<StatusBanner state="bad" title="Name is required">
					Add a metadata name before saving this virtual API key.
				</StatusBanner>
			) : null}
			{duplicateName ? (
				<StatusBanner state="warn" title="Name already exists">
					Another virtual key already uses this name. The key will still be created with a unique
					metadata id.
				</StatusBanner>
			) : null}
			{isNew ? (
				<FieldGroup
					label="Key value"
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'key')}
				>
					<Dropdown
						ariaLabel="Key value"
						value={keyMode}
						options={[
							{ value: 'auto', label: 'agw_sk_***** (auto generate)' },
							{ value: 'custom', label: 'Use custom key' }
						]}
						onChange={value => setKeyMode(value as 'auto' | 'custom')}
					/>
				</FieldGroup>
			) : (
				<FieldGroup
					label="Key value"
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
							{replaceKey ? 'Keep existing' : 'Edit'}
						</Button>
					</div>
				</FieldGroup>
			)}
			{isNew && keyMode === 'custom' ? (
				<Field
					label="Key value"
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
					<strong>Store raw key</strong>
					<small>
						{keyHashSupported
							? 'If unchecked, the key will not be shown again after saving.'
							: 'The raw key must be stored unless this page is served over HTTPS or localhost.'}
					</small>
				</Checkbox>
			) : null}
			<CollapsiblePolicySection
				icon={<CircleDollarSign size={17} />}
				title="Budgets"
				description="Cap how much this key can spend or consume, per rolling window or in total."
				summary={
					submitted && invalidBudgets ? (
						<Tag color="error">Invalid</Tag>
					) : budgets.length ? (
						`${budgets.length} ${budgets.length === 1 ? 'budget' : 'budgets'}`
					) : (
						'None'
					)
				}
			>
				{!props.databaseConfigured ? (
					<StatusBanner state="warn" title="Database required">
						API key budgets require <code>config.database</code> to be configured.
					</StatusBanner>
				) : null}
				<BudgetEditor
					budgets={budgets}
					apiKeyName={keyName(props.initial)}
					onChange={value => update({ budgets: value })}
				/>
				{submitted && invalidBudgets ? (
					<StatusBanner state="bad" title="Invalid budgets">
						Budget names must be present and unique, and amounts must be non-negative whole numbers.
					</StatusBanner>
				) : null}
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<Bot size={17} />}
				title="Model access"
				description="Limit which requested model names this key can use."
				summary={
					submitted && modelError ? (
						<Tag color="error">Invalid</Tag>
					) : modelAccess === 'unrestricted' ? (
						'Unrestricted'
					) : modelAccess === 'deny' ? (
						<Tag color="error">Deny all</Tag>
					) : (
						`${allowedModels.length} ${allowedModels.length === 1 ? 'pattern' : 'patterns'}`
					)
				}
			>
				<FieldGroup
					label="Access mode"
					tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'allowedModels')}
					hint={
						modelAccess === 'unrestricted'
							? 'This key can request any model.'
							: modelAccess === 'restricted'
								? 'Requests may only use models matching the patterns below.'
								: 'This key cannot request any model.'
					}
				>
					<SegmentedControl
						ariaLabel="Model access"
						value={modelAccess}
						options={[
							{ value: 'unrestricted', label: 'Unrestricted' },
							{ value: 'restricted', label: 'Selected models' },
							{ value: 'deny', label: 'Deny all' }
						]}
						onChange={value => update({ modelAccess: value })}
					/>
				</FieldGroup>
				{modelAccess === 'restricted' ? (
					<ListEditor
						label="Allowed model patterns"
						tooltip={props.help.field<VirtualApiKey>('LocalAPIKey', 'allowedModels')}
						values={allowedModels}
						onChange={value => update({ allowedModels: value })}
						placeholder="gpt-5.5 or openai/*"
						emptyText="No model patterns configured."
						suggestions={props.modelSuggestions}
					/>
				) : null}
				{submitted && modelError ? (
					<StatusBanner state="bad" title="Invalid model access">
						{modelError}
					</StatusBanner>
				) : null}
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<Tags size={17} />}
				title="Metadata"
				description="Attach custom metadata to requests authenticated with this key."
				summary={
					Object.keys(metadataValues).length
						? `${Object.keys(metadataValues).length} ${
								Object.keys(metadataValues).length === 1 ? 'entry' : 'entries'
							}`
						: 'None'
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
				<div className="empty-inline">No budgets configured. Usage is unlimited.</div>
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
										<strong>{budget.name.trim() || 'Untitled budget'}</strong>
										{live?.usage.exceeded ? <Tag color="error">Exceeded</Tag> : null}
									</div>
									<div className="button-row compact">
										<Button
											className="table-action"
											size="small"
											icon={editing ? <Check size={14} /> : <Pencil size={14} />}
											onClick={() => setEditingIndex(editing ? null : index)}
										>
											{editing ? 'Done' : 'Edit'}
										</Button>
										<Button
											className="table-action danger"
											size="small"
											aria-label={`Remove budget ${index + 1}`}
											icon={<Trash2 size={14} />}
											onClick={() => removeBudget(index)}
										>
											Remove
										</Button>
									</div>
								</header>
								{editing ? (
									<div className="api-key-budget-form">
										<Field label="Name" hint="Stable identifier used for accounting.">
											<Input
												value={budget.name}
												onChange={event =>
													updateBudget(index, { ...budget, name: event.target.value })
												}
												placeholder="monthly-spend"
											/>
										</Field>
										<Field
											label="Rolling window"
											hint="Examples: 24h, 7d, or 30d. Leave empty for a budget that never resets."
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
										<Field label="Limit amount">
											<InputNumber
												style={{ width: '100%' }}
												min={0}
												step={budget.limit.unit === 'USD' ? 0.01 : 1}
												aria-label={`Budget ${index + 1} amount`}
												value={Number.isFinite(budget.limit.amount) ? budget.limit.amount : null}
												onChange={value =>
													updateBudget(index, {
														...budget,
														limit: { ...budget.limit, amount: value ?? Number.NaN }
													})
												}
											/>
										</Field>
										<FieldGroup label="Limit unit">
											<SegmentedControl
												ariaLabel={`Budget ${index + 1} unit`}
												value={budget.limit.unit}
												options={[
													{ value: 'USD', label: 'USD' },
													{ value: 'Tokens', label: 'Tokens' }
												]}
												onChange={unit =>
													updateBudget(index, {
														...budget,
														limit: { ...budget.limit, unit }
													})
												}
											/>
										</FieldGroup>
										<FieldGroup label="When limit is reached" className="api-key-budget-form-wide">
											<SegmentedControl
												ariaLabel={`Budget ${index + 1} enforcement`}
												value={budget.onBudgetExceeded}
												options={[
													{ value: 'Block', label: 'Block requests', description: 'Return 429' },
													{ value: 'Audit', label: 'Audit only', description: 'Continue serving' }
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
					Add budget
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
		return <div className="api-key-budget-usage muted">Loading usage…</div>;
	}
	if (props.unavailable) {
		return <div className="api-key-budget-usage muted">Live usage is unavailable.</div>;
	}
	const { used, fraction, level } = budgetProgress(budget, live);
	return (
		<div className="api-key-budget-usage">
			<div className="api-key-budget-usage-row">
				<span>
					<strong>{budgetAmountLabel(used, budget.limit.unit)}</strong> of{' '}
					{budgetAmountLabel(budget.limit.amount, budget.limit.unit)} used
				</span>
				<span>
					{live
						? `${Math.round(fraction * 100)}% · ${
								live.window.end === null
									? 'never resets'
									: `resets ${formatRelativeTime(new Date(live.window.end).toISOString())}`
							}`
						: `No usage recorded yet · ${
								budget.window ? `${budget.window.rolling} rolling window` : 'never resets'
							}`}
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
	if (!Number.isFinite(amount)) return unit === 'USD' ? '$0' : '0 tokens';
	return unit === 'USD'
		? `$${amount.toLocaleString(undefined, { maximumFractionDigits: 9 })}`
		: `${formatNumber(amount)} tokens`;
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
	const labels: Record<string, string> = {
		strict: 'Strict',
		optional: 'Optional',
		permissive: 'Permissive'
	};
	return labels[mode] ?? mode;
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

function VirtualKeyValue(props: { apiKey: VirtualApiKey; revealed?: boolean; compact?: boolean }) {
	const [shown, setShown] = useState(props.revealed ?? false);
	if (!hasKeyValue(props.apiKey)) {
		return (
			<div className="virtual-key-value">
				<code>{keyDisplay(props.apiKey)}</code>
				<Tooltip focusable content="Only the hash is stored. This key cannot be shown again.">
					<LockKeyhole size={14} className="muted" aria-label="Hashed key" />
				</Tooltip>
			</div>
		);
	}
	const value = props.apiKey.key;
	return (
		<div className="virtual-key-value">
			<code>{shown ? value : keyDisplay(props.apiKey)}</code>
			<div className="virtual-key-value-actions">
				<Tooltip content={shown ? 'Hide full key' : 'Show full key'}>
					<Button
						className="table-action"
						aria-label={shown ? 'Hide full key' : 'Show full key'}
						icon={shown ? <EyeOff size={14} /> : <Eye size={14} />}
						onClick={() => setShown(current => !current)}
					>
						{props.compact ? null : shown ? 'Hide' : 'Show'}
					</Button>
				</Tooltip>
				<CopyButton value={value} layout="key" compact={props.compact} />
			</div>
		</div>
	);
}

function AllowedModelsSummary(props: { value?: string[] | null }) {
	if (props.value == null || props.value.includes('*'))
		return <span className="muted">All models</span>;
	if (!props.value.length) return <Tag color="error">Deny all</Tag>;
	return (
		<div className="key-models">
			<Tag>{props.value[0]}</Tag>
			{props.value.length > 1 ? (
				<Tooltip focusable content={props.value.slice(1).join(', ')}>
					<span className="muted">+{props.value.length - 1}</span>
				</Tooltip>
			) : null}
		</div>
	);
}

function BudgetSummary(props: {
	apiKeyName: string;
	value?: VirtualApiKeyBudget[];
	status?: BudgetStatusResponse;
}) {
	const budgets = props.value ?? [];
	if (!budgets.length) return <span className="muted">No budget</span>;
	if (!props.status) return <span className="muted">Usage unavailable</span>;
	const keys = contentKeys(budgets.map(budget => budget.name));
	return (
		<div className="key-budget-summary">
			{budgets.map((budget, index) => {
				const live = props.status?.budgets.find(
					item => item.apiKeyName === props.apiKeyName && item.name === budget.name
				);
				const { used, fraction, level } = budgetProgress(budget, live);
				return (
					<Tooltip
						key={keys[index]}
						content={`${budget.name} · ${budget.window ? `${budget.window.rolling} rolling window` : 'Lifetime'}`}
					>
						<div className="key-budget-summary-row">
							<span className="key-budget-summary-name">{budget.name}</span>
							<span className="muted">
								{budgetAmountLabel(used, budget.limit.unit)} /{' '}
								{budgetAmountLabel(budget.limit.amount, budget.limit.unit)} (
								{Math.round(fraction * 100)}%)
							</span>
							<div className="api-key-budget-meter">
								<div className={level} style={{ width: `${fraction * 100}%` }} />
							</div>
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
					<span className="muted">{key}:</span> {String(value)}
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
