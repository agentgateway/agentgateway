import { Link } from '@tanstack/react-router';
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
	Tags,
	Trash2,
	X
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import type { BudgetStatus, BudgetStatusResponse } from '@/api/budgetsApi';
import type { ConfigResource } from '@/api/configResourcesApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import { LostFieldsWarning, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
import {
	ButtonLink,
	ConfirmDialog,
	Drawer,
	Dropdown,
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
import { upsertApiKey } from '@/config';
import { contentKeys } from '@/contentKeys';
import {
	apiKeyRef,
	hasKeyValue,
	keyDisplay,
	keyHintMetadata,
	requiresMoreThanApiKey
} from '@/credentialDisplay';
import { useStickyQueryParam } from '@/drawerRouteState';
import type { AuthCredential } from '@/gateway-config';
import {
	useBudgetStatus,
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpsertConfigResource
} from '@/hooks';
import { ListEditor } from '@/policies/ListEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type { GatewayConfig, VirtualApiKey, VirtualApiKeyBudget } from '@/types';
import {
	type Feature,
	type FeatureKey,
	featureAccess,
	useAuthentication
} from '@/useAuthentication';

type KeyKind = 'identity.apiKey' | 'llm.apiKey';
type KeyResource = ConfigResource<KeyKind>;
const managedMetadataPrefix = 'agentgateway.dev/';

const keyHashSupported = Boolean(globalThis.crypto?.subtle);

const credentialLabels: Record<AuthCredential, string> = {
	oidc: 'SSO',
	apiKey: 'an API key',
	jwtAuth: 'a JWT',
	basicAuth: 'basic auth'
};
const featureLabels: Record<FeatureKey, string> = { llm: 'LLM', mcp: 'MCP', ui: 'UI' };

function keyAccess(feature: Feature) {
	const { all, any } = featureAccess(feature);
	const configured = Boolean(
		feature.policies.apiKey || feature.listeners.some(listener => listener.apiKey)
	);
	if (!configured)
		return {
			configured,
			usable: false,
			label: 'Not configured',
			color: 'default',
			text: 'No API key policy.'
		};
	const keyAlone =
		all.every(value => value === 'apiKey') &&
		(!feature.saved.length || feature.saved.includes('apiKey'));
	const available = feature.listeners.filter(
		listener => (feature.policies.apiKey || listener.apiKey) && !requiresMoreThanApiKey(listener)
	);
	if (keyAlone && available.length && available.length < feature.listeners.length)
		return {
			configured,
			usable: false,
			label: 'Varies by listener',
			color: 'default',
			text: 'Only some listeners accept a key on its own.'
		};
	const usable = keyAlone && available.length === feature.listeners.length;
	const needs = [
		all.map(value => credentialLabels[value]).join(' and '),
		any.map(value => credentialLabels[value]).join(' or ')
	]
		.filter(Boolean)
		.join(', and ');
	return {
		configured,
		usable,
		label: usable ? 'Accepted' : 'Needs more than a key',
		color: usable ? 'success' : 'default',
		text:
			keyAlone && !usable
				? 'The listeners that accept keys also require another sign-in method.'
				: needs
					? `Requires ${needs}.`
					: 'API keys are optional.'
	};
}

function useKeyAccess() {
	const { features, loading, unavailable, llmPolicyQuery, runtime } = useAuthentication();
	const known = !loading && !unavailable;
	const rows = known
		? (['llm', 'mcp', 'ui'] as const).flatMap(key => {
				const feature = features.find(item => item.key === key);
				return feature ? [{ key, ...keyAccess(feature) }] : [];
			})
		: [];
	return {
		rows,
		checkingPolicy: runtime.isLoading || llmPolicyQuery.isLoading,
		missingPolicy:
			(!!runtime.data?.config && !runtime.data.config.llm) ||
			(llmPolicyQuery.isSuccess &&
				!llmPolicyQuery.data.resources.some(row => row.id === 'apiKey' && row.value != null)),
		usableIn: rows.filter(row => row.usable).map(row => featureLabels[row.key]),
		llmUsable: !known || rows.some(row => row.key === 'llm' && row.configured)
	};
}

function KeyAccess({ access }: { access: ReturnType<typeof useKeyAccess> }) {
	if (!access.rows.length) return null;
	const change = (
		<ButtonLink to="/access/authentication" hash="apiKey">
			Change
		</ButtonLink>
	);
	if (!access.rows.some(row => row.configured))
		return (
			<StatusBanner state="warn" title="No features accept API keys" action={change}>
				Enable API keys in Authentication. Individual routes can have their own policies.
			</StatusBanner>
		);
	return (
		<Panel className="auth-summary key-access">
			<span className="key-access-title">Where global keys work</span>
			{access.rows.map(row => (
				<span className="auth-summary-item" key={row.key}>
					<strong>{featureLabels[row.key]}</strong>
					<Tooltip focusable content={row.text}>
						<Tag color={row.color}>{row.label}</Tag>
					</Tooltip>
				</span>
			))}
			{change}
		</Panel>
	);
}

export function KeysPage() {
	const runtime = useRuntimeInfo();
	const access = useKeyAccess();
	const llmEnabled = access.llmUsable;
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const keyQuery = useConfigResourcesByKind('identity.apiKey');
	const llmQuery = useConfigResourcesByKind('llm.apiKey');
	const modelQuery = useConfigResourcesByKind('llm.model');
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel');
	const keys = useMemo(
		(): KeyResource[] => [...(keyQuery.data?.resources ?? []), ...(llmQuery.data?.resources ?? [])],
		[keyQuery.data, llmQuery.data]
	);
	const showModels = llmEnabled || keys.some(row => row.kind === 'llm.apiKey');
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
		? keys.filter(({ value }) => normalizeKeyName(keyName(value)).includes(query))
		: keys;
	const isLoading = runtime.isLoading || keyQuery.isLoading || llmQuery.isLoading;
	const error = runtime.error ?? keyQuery.error ?? llmQuery.error;
	const upsertResource = useUpsertConfigResource();
	const deleteResource = useDeleteConfigResource();
	const budgetStatus = useBudgetStatus({
		enabled: keys.some(({ value }) => value.budgets?.length)
	});
	const help = useSchemaHelp();
	const [deleteKey, setDeleteKey] = useState<KeyResource | null>(null);
	const [createdKey, setCreatedKey] = useState<{ value: string; kind: KeyKind } | null>(null);
	const [keyDrawer, setKeyDrawer] = useStickyQueryParam('key');
	const kind = keyDrawer?.startsWith('llm.apiKey:') ? 'llm.apiKey' : 'identity.apiKey';
	const current = useLoadedRow(
		keys,
		kind,
		keyDrawer?.startsWith(`${kind}:`) ? keyDrawer.slice(kind.length + 1) : undefined
	);
	const kinds: KeyKind[] = [];
	if (!llmQuery.forbidden && !access.missingPolicy) kinds.push('llm.apiKey');
	if (!keyQuery.forbidden) kinds.push('identity.apiKey');
	const canCreate = kinds.length > 0 && !isLoading && !error && !access.checkingPolicy;
	const creating = keyDrawer === 'new' && canCreate;
	const saving = upsertResource.isPending || deleteResource.isPending;
	const saveError = upsertResource.error?.message ?? deleteResource.error?.message;
	const databaseBacked = hybrid && (!current || current.source === 'database');
	const diffConfig = useRawGatewayConfig({
		enabled: (creating || Boolean(current)) && !databaseBacked
	});
	function closeKeyDrawer() {
		setKeyDrawer(null, 'replace');
	}
	function saveKey(kind: KeyKind, key: VirtualApiKey, createdRawKey?: string) {
		const value = structuredClone(key);
		if (value.metadata && typeof value.metadata === 'object') {
			value.metadata = withoutServerMetadata(metadataObject(value.metadata));
		}
		upsertResource.mutate(
			{ kind, value, previousId: current?.id, row: current },
			{
				onSuccess: response => {
					setSearch('');
					closeKeyDrawer();
					// A key generated by the gateway is returned once, alongside its hash.
					const saved = response.resources[0]?.value as VirtualApiKey | undefined;
					const generated =
						saved && hasKeyValue(saved) && 'keyHash' in saved ? saved.key : undefined;
					const created = createdRawKey ?? generated;
					if (created) setCreatedKey({ value: created, kind });
				}
			}
		);
	}

	const newButton = canCreate && (
		<Button
			type="primary"
			icon={<Plus size={16} />}
			disabled={saving}
			onClick={() => setKeyDrawer('new')}
		>
			New key
		</Button>
	);
	return (
		<div className="page-stack">
			<PageHeader
				title="API Keys"
				description="Manage keys for apps and scripts."
				actions={keys.length ? newButton : null}
			/>
			<KeyAccess access={access} />
			{access.missingPolicy &&
				!llmQuery.forbidden &&
				(keyQuery.forbidden || runtime.data?.config?.llm) && (
					<StatusBanner state="warn" title="LLM-only keys unavailable">
						Configure llm.policies.apiKey to create LLM-only keys.
					</StatusBanner>
				)}
			{(keyQuery.forbidden || llmQuery.forbidden) && (
				<StatusBanner state="warn" title="Some keys are hidden">
					You do not have access to view{' '}
					{[keyQuery.forbidden && 'global', llmQuery.forbidden && 'LLM-only']
						.filter(Boolean)
						.join(' or ')}{' '}
					keys.
				</StatusBanner>
			)}
			{saveError && !current && !creating ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}

			<Panel>
				{!isLoading && !error && keys.length > 0 ? (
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
				) : keys.length === 0 ? (
					<div className="key-empty">
						<KeyRound size={24} />
						<div className="empty-state">
							<h3>No API keys</h3>
							{newButton}
						</div>
					</div>
				) : (
					<Table<KeyResource>
						rowKey={apiKeyRef}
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
								render: (_, { value: item, kind }) => (
									<>
										<strong>
											{keyName(item) || <span className="muted">Unnamed key</span>}
											{kind === 'llm.apiKey' && <Tag>LLM only</Tag>}
										</strong>
										<VirtualKeyValue apiKey={item} compact />
									</>
								)
							},
							{
								title: 'Model access',
								key: 'models',
								hidden: !showModels,
								width: '18%',
								render: (_, { kind, value: item }) =>
									llmEnabled || kind === 'llm.apiKey' ? (
										<AllowedModelsSummary value={item.allowedModels} />
									) : (
										'—'
									)
							},
							{
								title: 'Metadata',
								key: 'metadata',
								width: '18%',
								render: (_, { value: item }) => <MetadataSummary value={item.metadata} />
							},
							{
								title: 'Budget usage',
								key: 'budgets',
								hidden: !showModels && !keys.some(row => row.value.budgets?.length),
								width: '25%',
								render: (_, { value: item }) => (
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
												onClick={() => setKeyDrawer(apiKeyRef(item))}
											/>
										</Tooltip>
										<Tooltip
											content={
												hybrid && item.source === 'file'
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
												disabled={saving || (hybrid && item.source === 'file')}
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

			{creating || current ? (
				<KeyEditor
					key={keyDrawer}
					initial={current?.value ?? newVirtualKey()}
					config={diffConfig.data}
					databaseConfigured={Boolean(runtime.data?.config?.database)}
					modelSuggestions={modelSuggestions}
					previousId={current?.id}
					kinds={current ? [current.kind] : kinds}
					help={help}
					existingKeys={keys}
					databaseBacked={databaseBacked}
					saving={saving}
					saveError={saveError}
					onCancel={closeKeyDrawer}
					onSave={saveKey}
				/>
			) : null}
			{deleteKey ? (
				<ConfirmDialog
					title="Delete API key?"
					destructive
					confirmLabel="Delete key"
					confirmDisabled={saving}
					onCancel={() => setDeleteKey(null)}
					onConfirm={() => {
						deleteResource.mutate(
							{ kind: deleteKey.kind, id: deleteKey.id, row: deleteKey },
							{ onSuccess: () => setDeleteKey(null) }
						);
					}}
				>
					<p>
						Delete <strong>{virtualKeyDeleteLabel(deleteKey.value)}</strong>?{' '}
						{deleteKey.kind === 'llm.apiKey'
							? 'This affects LLM requests only.'
							: 'This affects every policy using this global key.'}{' '}
						This cannot be undone.
					</p>
				</ConfirmDialog>
			) : null}
			{createdKey ? (
				<ConfirmDialog
					title="Copy your new API key"
					confirmLabel="Done"
					cancelLabel={null}
					onCancel={() => {}}
					onConfirm={() => setCreatedKey(null)}
				>
					<p>This key will not be shown again. Copy it now.</p>
					<VirtualKeyValue apiKey={{ key: createdKey.value }} revealed />
					{createdKey.kind === 'llm.apiKey' ? (
						<p>This key is limited to the LLM API.</p>
					) : access.rows.length ? (
						<p>
							{access.usableIn.length ? (
								`Works with ${access.usableIn.join(' and ')}.`
							) : (
								<>
									A key alone won’t work on every listener for{' '}
									{access.rows.map(row => featureLabels[row.key]).join(', ')}.{' '}
									<Link to="/access/authentication" hash="apiKey">
										Change
									</Link>
								</>
							)}
						</p>
					) : null}
				</ConfirmDialog>
			) : null}
		</div>
	);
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
	previousId?: string;
	kinds: KeyKind[];
	help: SchemaHelp;
	existingKeys: KeyResource[];
	databaseConfigured: boolean;
	modelSuggestions: string[];
	databaseBacked: boolean;
	saving: boolean;
	saveError?: string | null;
	onCancel: () => void;
	onSave: (kind: KeyKind, key: VirtualApiKey, createdRawKey?: string) => void;
}) {
	const isNew = !props.previousId;
	const [kind, setKind] = useState(props.kinds[0]);
	const llmOnly = kind === 'llm.apiKey';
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
		kind,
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
	const duplicateName = isNew ? duplicateKeyName(name, kind, props.existingKeys) : false;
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
	const merged = useMergedEdits(props.previousId ? props.initial : undefined, virtualKey(), [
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
		props.onSave(kind, virtualKey, created);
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
			title={`${isNew ? 'Create' : 'Edit'} ${llmOnly ? 'LLM-only' : 'global'} API key`}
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
									original: props.previousId ? keyResourceForDisplay(props.initial) : {},
									modified: keyResourceForDisplay(merged.value)
								}
							: undefined
					}
					diffTitle={props.databaseBacked ? 'API key resource diff' : 'API key config diff'}
					saveLabel="Save key"
					saving={props.saving}
					saveDisabled={hashPending || !props.kinds.includes(kind)}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={() => Boolean(nextVirtualKey())}
					applyDiff={next => {
						const virtualKey = nextVirtualKey();
						if (virtualKey) {
							upsertApiKey(next, virtualKey, llmOnly, props.previousId);
						}
					}}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />
			{isNew && props.kinds.length > 1 && (
				<FieldGroup
					className="key-scope"
					label="Key scope"
					hint="Global keys are accepted by every API key policy, including those for MCP and the UI."
				>
					<SegmentedControl<KeyKind>
						ariaLabel="Key scope"
						value={kind}
						options={[
							{ value: 'llm.apiKey', label: 'LLM only' },
							{ value: 'identity.apiKey', label: 'Global' }
						]}
						onChange={setKind}
					/>
				</FieldGroup>
			)}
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
					Add a metadata name before saving this API key.
				</StatusBanner>
			) : null}
			{duplicateName ? (
				<StatusBanner state="warn" title="Name already exists">
					Another {llmOnly ? 'LLM-only' : 'global'} key already uses this name. The key will still
					be created with a unique metadata id.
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
				description={
					llmOnly
						? 'Limit spending or tokens per rolling window or in total.'
						: 'A budget applies everywhere this key authenticates. Reaching the limit can block other requests, including MCP and UI access.'
				}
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

function keyName(key: VirtualApiKey) {
	const metadata = metadataObject(key.metadata);
	return typeof metadata.name === 'string' ? metadata.name : '';
}

function virtualKeyDeleteLabel(key: VirtualApiKey) {
	const name = keyName(key).trim();
	return name || keyDisplay(key);
}

function duplicateKeyName(name: string, kind: KeyKind, keys: KeyResource[]) {
	const normalized = normalizeKeyName(name);
	if (!normalized) return false;
	return keys.some(row => row.kind === kind && normalizeKeyName(keyName(row.value)) === normalized);
}

function normalizeKeyName(name: string) {
	return name.trim().toLowerCase();
}

function keyResourceForDisplay(key: VirtualApiKey) {
	const value = structuredClone(key);
	if (value.metadata && typeof value.metadata === 'object') {
		value.metadata = withoutServerMetadata(metadataObject(value.metadata));
	}
	return value;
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
