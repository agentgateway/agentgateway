import { Link } from '@tanstack/react-router';
import { Button, Checkbox, Input, Table, Tag } from 'antd';
import { Info, Pencil, Plus, Server, ShieldCheck, SlidersHorizontal, Trash2 } from 'lucide-react';
import { useState } from 'react';

import type {
	ConfigResource,
	McpSettingsResource,
	McpTargetResource
} from '@/api/configResourcesApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { LostFieldsWarning, useChangedFields, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import { GatewayBindingEditor, type GatewayBindingValue } from '@/components/GatewayBindingEditor';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import {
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
import { makeEmptyMcpTarget, mcpSettingsFields } from '@/config';
import { useStickyQueryParam } from '@/drawerRouteState';
import {
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useRuntimeInfo,
	useUpsertConfigResource
} from '@/hooks';
import { tr } from '@/i18n';
import { splitMcpResourceId, trimTrailingSlash } from '@/mcp';
import { BackendPoliciesField } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection, PolicySection } from '@/policies/PolicyLayout';
import { parseYamlText, toYamlMappingText } from '@/policies/policyUtils';
import { type SchemaHelp, useSchemaHelp } from '@/schemaHelp';
import type {
	GatewayConfig,
	McpConfig,
	McpEndpoint,
	McpFailureMode,
	McpPrefixMode,
	McpStatefulMode,
	McpTarget,
	McpTargetKind
} from '@/types';

const targetKinds: McpTargetKind[] = ['mcp', 'sse', 'stdio', 'openapi'];

type McpSettingsPatch = Partial<
	Omit<McpConfig, 'gateways' | 'port' | 'statefulMode' | 'dnsRebindingProtection'>
> & {
	statefulMode?: McpStatefulMode | null;
	gateways?: McpConfig['gateways'] | null;
	port?: number | null;
	dnsRebindingProtection?: boolean | null;
};

type McpServerRow = Pick<ConfigResource<'mcp.target'>, 'id' | 'source'> & {
	target: McpTarget;
	endpoint?: string;
};

export function McpServersPage() {
	const [serverDrawer, setServerDrawer] = useStickyQueryParam('server');
	const settingsOpen = serverDrawer === 'settings';
	const [settingsEndpoint, setSettingsEndpoint] = useState<string | null>(null);
	const settingsDrawerOpen = settingsOpen || settingsEndpoint !== null;
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const targetQuery = useConfigResourcesByKind('mcp.target');
	const policyQuery = useConfigResourcesByKind('mcp.policy');
	const settingsQuery = useConfigResourcesByKind('mcp.settings');
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway', {
		enabled: settingsOpen && settingsEndpoint === null
	});
	const upsertResource = useUpsertConfigResource();
	const deleteResource = useDeleteConfigResource();
	const help = useSchemaHelp();
	const targets: McpServerRow[] = (targetQuery.data?.resources ?? []).map(
		({ id, source, value: { endpoint, ...target } }) => ({ id, source, target, endpoint })
	);
	const scopedPaths = new Set(targets.flatMap(({ endpoint }) => endpoint ?? []));
	const overrideCounts = new Map<string, number>();
	for (const { id } of policyQuery.data?.resources ?? []) {
		const { endpoint } = splitMcpResourceId(id);
		if (!endpoint) continue;
		scopedPaths.add(endpoint);
		overrideCounts.set(endpoint, (overrideCounts.get(endpoint) ?? 0) + 1);
	}
	const settings = settingsQuery.data?.resources ?? [];
	const settingOverrideFields = new Map<string, Set<string>>();
	for (const { id, value } of settings) {
		if (id === 'default') continue;
		scopedPaths.add(id);
		const fields = settingOverrideFields.get(id) ?? new Set<string>();
		for (const field of mcpSettingsFields) {
			if (value[field] != null) fields.add(field);
		}
		settingOverrideFields.set(id, fields);
	}
	const endpointPaths = [...scopedPaths].filter(path => path !== '/mcp');
	const rowsByEndpoint = new Map<string, McpServerRow[]>();
	if (!scopedPaths.has('/mcp')) rowsByEndpoint.set('/mcp', []);
	for (const path of scopedPaths) rowsByEndpoint.set(path, []);
	for (const row of targets) rowsByEndpoint.get(row.endpoint ?? '/mcp')?.push(row);
	const mcpEndpointHasTargets = targets.some(row => row.endpoint === '/mcp');
	const isLoading =
		runtime.isLoading || targetQuery.isLoading || policyQuery.isLoading || settingsQuery.isLoading;
	const error = runtime.error ?? targetQuery.error ?? policyQuery.error ?? settingsQuery.error;
	const settingsLoading = runtime.isLoading || settingsQuery.isLoading || gatewayQuery.isLoading;
	const settingsError = runtime.error ?? settingsQuery.error ?? gatewayQuery.error;
	const sharedSettings = {
		...settings.find(resource => resource.id === 'default' && resource.source === 'database')
			?.value,
		...settings.find(resource => resource.id === 'default' && resource.source === 'file')?.value
	};
	const settingsId = settingsEndpoint ?? 'default';
	const fileSettings = settings.find(
		resource => resource.id === settingsId && resource.source === 'file'
	)?.value;
	const storedSettings = settings.find(
		resource => resource.id === settingsId && resource.source === 'database'
	)?.value;
	const fileOwnedSettingFields = hybrid
		? new Set(mcpSettingsFields.filter(field => Object.hasOwn(fileSettings ?? {}, field)))
		: undefined;
	const saving = upsertResource.isPending || deleteResource.isPending;
	const saveError = upsertResource.error?.message ?? deleteResource.error?.message ?? null;
	const [newEndpoint, setNewEndpoint] = useState<string>();
	const [deletingServer, setDeletingServer] = useState<string | null>(null);
	const linkedTarget =
		serverDrawer && serverDrawer !== 'new' && serverDrawer !== 'settings'
			? targets.find(target => target.id === serverDrawer)
			: null;
	const activeEditing =
		serverDrawer === 'new'
			? { target: makeEmptyMcpTarget(), endpoint: newEndpoint }
			: linkedTarget
				? {
						previousId: linkedTarget.id,
						endpoint: linkedTarget.endpoint,
						target: structuredClone(linkedTarget.target)
					}
				: null;

	const targetRows = targetQuery.data?.resources;
	const editingRow = useLoadedRow(targetRows, 'mcp.target', activeEditing?.previousId);
	const deletingRow = useLoadedRow(targetRows, 'mcp.target', deletingServer ?? undefined);

	function openNewServer(endpoint?: string) {
		setNewEndpoint(endpoint);
		setServerDrawer('new');
	}

	function closeSettingsDrawer() {
		if (settingsEndpoint !== null) setSettingsEndpoint(null);
		else closeServerDrawer();
	}

	function closeServerDrawer() {
		setNewEndpoint(undefined);
		setServerDrawer(null, 'replace');
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('mcpTraffic.mcpServers.title')}
				description={tr('mcpTraffic.mcpServers.description')}
				actions={
					<div className="button-row">
						<Button
							icon={<SlidersHorizontal size={16} />}
							onClick={() => setServerDrawer('settings')}
						>
							{tr('nav.settings')}
						</Button>
						<Button type="primary" icon={<Plus size={16} />} onClick={() => openNewServer()}>
							{tr('mcpTraffic.mcpServers.addServer')}
						</Button>
					</div>
				}
			/>

			{saveError && !activeEditing && !settingsDrawerOpen ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{saveError}
				</StatusBanner>
			) : null}
			{upsertResource.isSuccess || deleteResource.isSuccess ? (
				<StatusBanner state="ok" title={tr('mcpTraffic.shared.configurationSaved')} />
			) : null}

			{isLoading || error || targetQuery.forbidden || scopedPaths.size === 0 ? (
				<Panel>
					{isLoading ? (
						<StatusBanner state="loading" title={tr('mcpTraffic.mcpServers.loading')} />
					) : error ? (
						<StatusBanner state="bad" title={tr('mcpTraffic.shared.configurationApiUnavailable')}>
							{error.message}
						</StatusBanner>
					) : targetQuery.forbidden ? (
						<EmptyState
							title={tr('mcpTraffic.mcpServers.hiddenTitle')}
							description={tr('mcpTraffic.mcpServers.hiddenDescription')}
						/>
					) : targets.length === 0 ? (
						<EmptyState
							title={tr('mcpTraffic.mcpServers.emptyTitle')}
							description={tr('mcpTraffic.mcpServers.emptyDescription')}
							action={
								<Button type="primary" icon={<Server size={16} />} onClick={() => openNewServer()}>
									{tr('mcpTraffic.mcpServers.addServer')}
								</Button>
							}
						/>
					) : (
						<McpServerTable
							rows={targets}
							hybrid={hybrid}
							saving={saving}
							onEdit={setServerDrawer}
							onDelete={setDeletingServer}
						/>
					)}
				</Panel>
			) : (
				[...rowsByEndpoint].map(([path, rows]) => {
					const overrides = overrideCounts.get(path) ?? 0;
					const settingOverrides = settingOverrideFields.get(path)?.size ?? 0;
					return (
						<Panel key={path} className="mcp-endpoint-panel">
							<div className="mcp-endpoint-header">
								<div>
									<h3>{path}</h3>
									<p>{tr('mcpTraffic.mcpServers.serverCount', { count: rows.length })}</p>
								</div>
								<div className="page-actions">
									<Link to="/mcp/policies" search={{ endpoint: path }}>
										<Button size="small" icon={<ShieldCheck size={14} />}>
											{tr('nav.policies')}
											{overrides ? (
												<Tag color="purple">
													{tr('mcpTraffic.mcpServers.overrideCount', { count: overrides })}
												</Tag>
											) : null}
										</Button>
									</Link>
									<Button
										size="small"
										icon={<SlidersHorizontal size={14} />}
										onClick={() => setSettingsEndpoint(path)}
									>
										{tr('nav.settings')}
										{settingOverrides ? (
											<Tag color="purple">
												{tr('mcpTraffic.mcpServers.overrideCount', { count: settingOverrides })}
											</Tag>
										) : null}
									</Button>
									<Button
										size="small"
										icon={<Plus size={14} />}
										onClick={() => openNewServer(path === '/mcp' ? undefined : path)}
									>
										{tr('mcpTraffic.mcpServers.addServer')}
									</Button>
								</div>
							</div>
							{rows.length ? (
								<McpServerTable
									rows={rows}
									hybrid={hybrid}
									saving={saving}
									onEdit={setServerDrawer}
									onDelete={setDeletingServer}
								/>
							) : null}
						</Panel>
					);
				})
			)}

			{activeEditing && !isLoading && !error ? (
				<McpServerEditor
					key={activeEditing.previousId ?? 'new'}
					initial={activeEditing.target}
					initialEndpoint={activeEditing.endpoint}
					endpointOptions={endpointPaths}
					mcpEndpointHasTargets={mcpEndpointHasTargets}
					previousId={activeEditing.previousId}
					allowHybridWrite={!activeEditing.previousId || linkedTarget?.source === 'database'}
					help={help}
					saving={saving}
					saveError={saveError}
					onCancel={closeServerDrawer}
					onSave={(value, previousId) => {
						upsertResource.mutate(
							{ kind: 'mcp.target', value, previousId, row: editingRow },
							{
								onSuccess: closeServerDrawer
							}
						);
					}}
				/>
			) : null}
			{settingsDrawerOpen && (settingsLoading || settingsError) ? (
				<Drawer
					title={
						settingsEndpoint
							? tr('mcpTraffic.mcpServers.settingsForEndpoint', { endpoint: settingsEndpoint })
							: tr('nav.settings')
					}
					onClose={closeSettingsDrawer}
				>
					{settingsLoading ? (
						<StatusBanner state="loading" title={tr('mcpTraffic.mcpServers.loadingSettings')} />
					) : (
						<StatusBanner state="bad" title={tr('mcpTraffic.shared.configurationApiUnavailable')}>
							{settingsError?.message}
						</StatusBanner>
					)}
				</Drawer>
			) : settingsDrawerOpen ? (
				<McpSettingsDrawer
					key={settingsId}
					endpoint={settingsEndpoint ?? undefined}
					sharedSettings={sharedSettings}
					config={{
						gateways: Object.fromEntries(
							(gatewayQuery.data?.resources ?? []).map(({ id, value }) => [id, value])
						)
					}}
					mcp={{ ...storedSettings, ...fileSettings }}
					readOnlyFields={fileOwnedSettingFields}
					help={help}
					saving={saving}
					saveError={saveError}
					onClose={closeSettingsDrawer}
					onSave={value => {
						const done = { onSuccess: closeSettingsDrawer };
						// A stored resource without settings would keep an otherwise empty endpoint alive.
						if (settingsEndpoint && hybrid && Object.keys(value).length === 0) {
							if (storedSettings) {
								deleteResource.mutate({ kind: 'mcp.settings', id: settingsId }, done);
							} else {
								closeSettingsDrawer();
							}
							return;
						}
						upsertResource.mutate(
							{
								kind: 'mcp.settings',
								value: settingsEndpoint ? { ...value, endpoint: settingsEndpoint } : value
							},
							done
						);
					}}
				/>
			) : null}
			{deletingServer ? (
				<ConfirmDialog
					title={tr('mcpTraffic.mcpServers.deleteConfirmTitle')}
					destructive
					confirmLabel={tr('mcpTraffic.mcpServers.deleteServer')}
					confirmDisabled={saving}
					onCancel={() => setDeletingServer(null)}
					onConfirm={() => {
						deleteResource.mutate(
							{ kind: 'mcp.target', id: deletingServer, row: deletingRow },
							{
								onSuccess: () => setDeletingServer(null)
							}
						);
					}}
				>
					<p>{renderDeleteServerBody(deletingServer)}</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function McpServerTable(props: {
	rows: McpServerRow[];
	hybrid: boolean;
	saving: boolean;
	onEdit: (id: string) => void;
	onDelete: (id: string) => void;
}) {
	return (
		<Table<McpServerRow>
			className="mcp-server-table"
			rowKey="id"
			dataSource={props.rows}
			pagination={false}
			tableLayout="fixed"
			columns={[
				{
					title: tr('mcpTraffic.shared.name'),
					key: 'name',
					width: '24%',
					className: 'strong',
					render: (_, { target }) => {
						const warnings = targetWarnings(target);
						return (
							<>
								{target.name}
								{warnings.length ? (
									<Tooltip content={warnings.join(' ')}>
										<Tag color="warning">
											{tr('mcpTraffic.mcpServers.warningCount', { count: warnings.length })}
										</Tag>
									</Tooltip>
								) : null}
							</>
						);
					}
				},
				{
					title: tr('mcpTraffic.mcpServers.transport'),
					key: 'transport',
					width: 160,
					render: (_, { target }) => <Tag>{transportLabel(targetKind(target))}</Tag>
				},
				{
					title: tr('mcpTraffic.shared.target'),
					key: 'target',
					ellipsis: true,
					render: (_, { target }) => <code>{targetEndpoint(target)}</code>
				},
				{
					key: 'actions',
					align: 'right',
					width: 104,
					onHeaderCell: () => ({ 'aria-label': tr('mcpTraffic.shared.actions') }),
					render: (_, { id, source }) => {
						const canDelete = !props.hybrid || source === 'database';
						return (
							<div className="row-actions">
								<Tooltip content={tr('mcpTraffic.mcpServers.editServer')}>
									<Button
										aria-label={tr('mcpTraffic.mcpServers.editServer')}
										icon={<Pencil size={16} />}
										onClick={() => props.onEdit(id)}
									/>
								</Tooltip>
								<Tooltip
									content={
										canDelete
											? tr('mcpTraffic.mcpServers.deleteServer')
											: tr('mcpTraffic.mcpServers.fileOwnedDeleteDisabled')
									}
								>
									<Button
										danger
										aria-label={tr('mcpTraffic.mcpServers.deleteServer')}
										icon={<Trash2 size={16} />}
										disabled={props.saving || !canDelete}
										onClick={() => props.onDelete(id)}
									/>
								</Tooltip>
							</div>
						);
					}
				}
			]}
		/>
	);
}

export function McpSettingsDrawer(props: {
	config?: Pick<GatewayConfig, 'gateways'> | null;
	endpoint?: string;
	sharedSettings?: McpSettingsResource;
	mcp?: McpSettingsResource | null;
	readOnlyFields?: ReadonlySet<string>;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string | null;
	onClose: () => void;
	onSave: (settings: McpSettingsResource) => void;
}) {
	return (
		<Drawer
			title={
				props.endpoint
					? tr('mcpTraffic.mcpServers.settingsForEndpoint', { endpoint: props.endpoint })
					: tr('nav.settings')
			}
			onClose={props.onClose}
			error={props.saveError}
		>
			<McpSettings
				config={props.config}
				endpoint={props.endpoint}
				sharedSettings={props.sharedSettings}
				mcp={props.mcp}
				readOnlyFields={props.readOnlyFields}
				help={props.help}
				saving={props.saving}
				onSave={props.onSave}
			/>
		</Drawer>
	);
}

function McpSettings(props: {
	config?: Pick<GatewayConfig, 'gateways'> | null;
	endpoint?: string;
	sharedSettings?: McpSettingsResource;
	mcp?: McpSettingsResource | null;
	readOnlyFields?: ReadonlySet<string>;
	help: SchemaHelp;
	saving: boolean;
	onSave: (settings: McpSettingsResource) => void;
}) {
	const [binding, setBinding] = useState<GatewayBindingValue>({
		gateways: props.mcp?.gateways ?? null,
		port: props.mcp?.port ?? null
	});
	// Settings an endpoint leaves unset come from the shared settings.
	const shared = props.sharedSettings;
	const inheritLabel = (value?: string | null) =>
		value
			? tr('mcpTraffic.mcpServers.settings.inheritWithValue', { value })
			: tr('mcpTraffic.mcpServers.settings.inherit');
	const inheritDescription = tr('mcpTraffic.mcpServers.settings.inheritDescription');
	const overrideHint = props.endpoint
		? tr('mcpTraffic.mcpServers.settings.overrideHint')
		: undefined;
	const [statefulMode, setStatefulMode] = useState<McpStatefulMode | 'inherit'>(
		props.mcp?.statefulMode ?? (props.endpoint ? 'inherit' : 'stateful')
	);
	const [prefixMode, setPrefixMode] = useState<McpPrefixMode | 'inherit'>(
		props.mcp?.prefixMode ?? (props.endpoint ? 'inherit' : 'conditional')
	);
	const [failureMode, setFailureMode] = useState<McpFailureMode | 'inherit'>(
		props.mcp?.failureMode ?? (props.endpoint ? 'inherit' : 'failClosed')
	);
	const [sseKeepAlive, setSseKeepAlive] = useState(props.mcp?.sseKeepAlive ?? '');
	const [server, setServer] = useState({
		name: props.mcp?.server?.name ?? '',
		version: props.mcp?.server?.version ?? '',
		title: props.mcp?.server?.title ?? '',
		instructions: props.mcp?.server?.instructions ?? ''
	});
	const serverOverrides = Object.fromEntries(
		Object.entries(server).filter(([, value]) => value.trim())
	);
	const serverReadOnly = props.readOnlyFields?.has('server');
	const patch: McpSettingsPatch = {
		...(props.endpoint
			? {}
			: {
					gateways: binding.gateways ?? [],
					port: binding.gateways != null && binding.gateways.length > 0 ? null : binding.port
				}),
		statefulMode: statefulMode === 'inherit' ? null : statefulMode,
		prefixMode: prefixMode === 'inherit' ? null : prefixMode,
		failureMode: failureMode === 'inherit' ? null : failureMode,
		sseKeepAlive: sseKeepAlive.trim() || null,
		dnsRebindingProtection: props.mcp?.dnsRebindingProtection ?? null,
		server: Object.keys(serverOverrides).length > 0 ? serverOverrides : null
	};
	// The settings resource is replaced as a whole. Fields the form was not used to change keep
	// their configured value, so defaults the form displays are not written.
	const writable = (settings: object) =>
		Object.fromEntries(
			Object.entries(settings).filter(
				([field, value]) =>
					value != null &&
					mcpSettingsFields.some(known => known === field) &&
					!props.readOnlyFields?.has(field)
			)
		) as McpSettingsResource;
	const original = writable(props.mcp ?? {});
	const settings = useChangedFields(original, writable(patch));
	const bindingReadOnly = Boolean(
		props.readOnlyFields?.has('gateways') || props.readOnlyFields?.has('port')
	);

	return (
		<form
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(settings);
			}}
		>
			{props.readOnlyFields?.size ? (
				<StatusBanner state="warn" title={tr('mcpTraffic.mcpServers.settings.fileOwnedTitle')}>
					{tr('mcpTraffic.mcpServers.settings.fileOwnedDescription')}
				</StatusBanner>
			) : null}
			{props.endpoint ? null : (
				<PolicySection
					icon={<Server size={17} />}
					title={tr('mcpTraffic.mcpServers.settings.gatewayBindingTitle')}
					description={tr('mcpTraffic.mcpServers.settings.gatewayBindingDescription')}
				>
					<div className="form-grid">
						<GatewayBindingEditor
							config={props.config}
							value={binding}
							defaultPort={3000}
							portLabel={tr('mcpTraffic.shared.port')}
							portPlaceholder="3000"
							portTooltip={props.help.field<McpConfig>(
								'LocalSimpleMcpConfig',
								'port',
								tr('mcpTraffic.mcpServers.settings.portTooltip')
							)}
							disabled={bindingReadOnly}
							onChange={setBinding}
						/>
					</div>
				</PolicySection>
			)}
			<CollapsiblePolicySection
				icon={<SlidersHorizontal size={17} />}
				title={tr('mcpTraffic.mcpServers.settings.behaviorTitle')}
				description={tr('mcpTraffic.mcpServers.settings.behaviorDescription')}
			>
				<div className="form-grid">
					<FieldGroup
						label={tr('mcpTraffic.mcpServers.settings.stateMode')}
						hint={statefulMode === 'inherit' ? undefined : overrideHint}
						tooltip={props.help.field<McpConfig>(
							'LocalSimpleMcpConfig',
							'statefulMode',
							tr('mcpTraffic.mcpServers.settings.stateModeTooltip')
						)}
					>
						<EnumSelector
							ariaLabel={tr('mcpTraffic.mcpServers.settings.stateMode')}
							value={statefulMode}
							options={[
								...(props.endpoint
									? [
											{
												value: 'inherit' as const,
												label: inheritLabel(shared?.statefulMode ?? 'stateful'),
												description: inheritDescription
											}
										]
									: []),
								{
									value: 'stateless',
									label: tr('mcpTraffic.mcpServers.settings.stateless'),
									description: tr('mcpTraffic.mcpServers.settings.statelessDescription')
								},
								{
									value: 'stateful',
									label: tr('mcpTraffic.mcpServers.settings.stateful'),
									description: tr('mcpTraffic.mcpServers.settings.statefulDescription')
								}
							]}
							schema={props.help.node([
								'$defs',
								'LocalSimpleMcpConfig',
								'properties',
								'statefulMode'
							])}
							disabled={props.readOnlyFields?.has('statefulMode')}
							onChange={setStatefulMode}
						/>
					</FieldGroup>
					<FieldGroup
						label={tr('mcpTraffic.mcpServers.settings.prefixMode')}
						hint={prefixMode === 'inherit' ? undefined : overrideHint}
						tooltip={props.help.field<McpConfig>(
							'LocalSimpleMcpConfig',
							'prefixMode',
							tr('mcpTraffic.mcpServers.settings.prefixModeTooltip')
						)}
					>
						<EnumSelector
							ariaLabel={tr('mcpTraffic.mcpServers.settings.prefixMode')}
							value={prefixMode}
							options={[
								...(props.endpoint
									? [
											{
												value: 'inherit' as const,
												label: inheritLabel(shared?.prefixMode ?? 'conditional'),
												description: inheritDescription
											}
										]
									: []),
								{
									value: 'conditional',
									label: tr('mcpTraffic.mcpServers.settings.prefixConditional')
								},
								{ value: 'always', label: tr('mcpTraffic.mcpServers.settings.prefixAlways') },
								{ value: 'never', label: tr('mcpTraffic.mcpServers.settings.prefixNever') }
							]}
							schema={props.help.node([
								'$defs',
								'LocalSimpleMcpConfig',
								'properties',
								'prefixMode'
							])}
							disabled={props.readOnlyFields?.has('prefixMode')}
							onChange={setPrefixMode}
						/>
					</FieldGroup>
					<FieldGroup
						label={tr('mcpTraffic.mcpServers.settings.failureMode')}
						hint={failureMode === 'inherit' ? undefined : overrideHint}
						tooltip={props.help.field<McpConfig>('LocalSimpleMcpConfig', 'failureMode')}
					>
						<EnumSelector
							ariaLabel={tr('mcpTraffic.mcpServers.settings.failureMode')}
							value={failureMode}
							options={[
								...(props.endpoint
									? [
											{
												value: 'inherit' as const,
												label: inheritLabel(shared?.failureMode),
												description: inheritDescription
											}
										]
									: []),
								{ value: 'failClosed', label: tr('mcpTraffic.mcpServers.settings.failClosed') },
								{ value: 'failOpen', label: tr('mcpTraffic.mcpServers.settings.failOpen') }
							]}
							schema={props.help.node(['$defs', 'McpBackendFailureMode'])}
							disabled={props.readOnlyFields?.has('failureMode')}
							onChange={setFailureMode}
						/>
					</FieldGroup>
					<Field
						label={tr('mcpTraffic.mcpServers.settings.sseKeepAlive')}
						hint={sseKeepAlive.trim() ? overrideHint : undefined}
						tooltip={props.help.field<McpConfig>('LocalSimpleMcpConfig', 'sseKeepAlive')}
					>
						<Input
							value={sseKeepAlive}
							disabled={props.readOnlyFields?.has('sseKeepAlive')}
							onChange={event => setSseKeepAlive(event.target.value)}
							placeholder={shared?.sseKeepAlive ?? '15s'}
						/>
					</Field>
				</div>
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<Info size={17} />}
				title={tr('mcpTraffic.mcpServers.settings.serverInfoTitle')}
				description={
					props.endpoint
						? tr('mcpTraffic.mcpServers.settings.serverInfoEndpointDescription')
						: tr('mcpTraffic.mcpServers.settings.serverInfoSharedDescription')
				}
				summary={
					props.endpoint && Object.keys(serverOverrides).length > 0 ? (
						<Tag color="purple">{tr('mcpTraffic.mcpServers.settings.overrideTag')}</Tag>
					) : undefined
				}
			>
				<div className="form-grid">
					<Field
						label={tr('mcpTraffic.shared.name')}
						tooltip={props.help.field<NonNullable<McpConfig['server']>>(
							'McpServerOverrides',
							'name'
						)}
					>
						<Input
							value={server.name}
							disabled={serverReadOnly}
							onChange={event => setServer({ ...server, name: event.target.value })}
							placeholder="agentgateway"
						/>
					</Field>
					<Field
						label={tr('mcpTraffic.mcpServers.settings.version')}
						tooltip={props.help.field<NonNullable<McpConfig['server']>>(
							'McpServerOverrides',
							'version'
						)}
					>
						<Input
							value={server.version}
							disabled={serverReadOnly}
							onChange={event => setServer({ ...server, version: event.target.value })}
						/>
					</Field>
					<Field
						label={tr('mcpTraffic.mcpServers.settings.titleField')}
						tooltip={props.help.field<NonNullable<McpConfig['server']>>(
							'McpServerOverrides',
							'title'
						)}
					>
						<Input
							value={server.title}
							disabled={serverReadOnly}
							onChange={event => setServer({ ...server, title: event.target.value })}
						/>
					</Field>
				</div>
				<Field
					label={tr('mcpTraffic.mcpServers.settings.instructions')}
					tooltip={props.help.field<NonNullable<McpConfig['server']>>(
						'McpServerOverrides',
						'instructions'
					)}
				>
					<Input.TextArea
						value={server.instructions}
						disabled={serverReadOnly}
						onChange={event => setServer({ ...server, instructions: event.target.value })}
					/>
				</Field>
			</CollapsiblePolicySection>
			<ConfigDiffSaveActions
				diffTitle={tr('mcpTraffic.mcpServers.settings.diffTitle')}
				saveLabel={tr('mcpTraffic.mcpServers.settings.saveSettings')}
				saving={props.saving}
				saveDisabled={mcpSettingsFields
					.filter(field => !props.endpoint || (field !== 'gateways' && field !== 'port'))
					.every(field => props.readOnlyFields?.has(field))}
				onSave={() => props.onSave(settings)}
				resourceDiff={{ original, modified: settings }}
			/>
		</form>
	);
}

type McpServerForm = ReturnType<typeof formFrom>;

// The form state for a target: from the saved config, or from raw mode.
function formFrom(target: McpTarget) {
	const kind = targetKind(target);
	const stdio = 'stdio' in target ? target.stdio : undefined;
	const schema = 'openapi' in target ? target.openapi?.schema : undefined;
	const schemaMode = schemaSourceMode(schema);
	return {
		// The target itself, for the fields the form does not edit.
		source: target,
		name: target.name ?? '',
		kind,
		url: networkUrl(networkTarget(target), kind),
		cmd: stdio?.cmd ?? '',
		args: (stdio?.args ?? []).join(' '),
		envText: toYamlMappingText(stdio?.env),
		clearEnv: Boolean(stdio?.clear_env),
		schemaMode,
		schemaValue: schemaSourceValue(schema, schemaMode),
		policies: target.policies
	};
}

function McpServerEditor(props: {
	initial: McpTarget;
	initialEndpoint?: string;
	endpointOptions: string[];
	mcpEndpointHasTargets: boolean;
	previousId?: string;
	allowHybridWrite: boolean;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string | null;
	onCancel: () => void;
	onSave: (value: McpTargetResource, previousId?: string) => void;
}) {
	const [form, setForm] = useState(() => formFrom(props.initial));
	const [initialForm] = useState(form);
	const [endpointText, setEndpointText] = useState(props.initialEndpoint ?? '');
	// An existing server stays where it is until the endpoint is edited. Otherwise servers for /mcp
	// go in the top-level list, unless an explicit /mcp endpoint already lists them.
	const typedEndpoint = trimTrailingSlash(endpointText.trim());
	const endpoint =
		props.previousId && endpointText === (props.initialEndpoint ?? '')
			? props.initialEndpoint
			: typedEndpoint && typedEndpoint !== '/mcp'
				? typedEndpoint
				: props.mcpEndpointHasTargets
					? '/mcp'
					: undefined;
	const {
		source,
		name,
		kind,
		url,
		cmd,
		args,
		envText,
		clearEnv,
		schemaMode,
		schemaValue,
		policies
	} = form;
	const network = networkTarget(source);
	const [error, setError] = useState<string | null>(null);
	// A target naming a backend takes that backend's policies; editing the URL
	// connects it directly instead.
	const backendReference =
		network && 'backend' in network && url.trim() === networkUrl(network, targetKind(source))
			? String(network.backend)
			: null;

	const merged = useMergedEdits(props.previousId ? props.initial : undefined, safeTargetPreview(), [
		'$defs',
		'LocalMcpTarget'
	]);
	const resource = { ...(merged.value as McpTarget), endpoint };

	function targetPreview() {
		const base = {
			...source,
			name: name.trim(),
			// The gateway rejects target policies on stdio and backend references.
			policies: kind === 'stdio' || backendReference ? undefined : policies
		} as McpTarget;
		delete (base as Record<string, unknown>).mcp;
		delete (base as Record<string, unknown>).sse;
		delete (base as Record<string, unknown>).stdio;
		delete (base as Record<string, unknown>).openapi;
		if (kind === 'stdio') {
			const env = envText.trim() ? parseEnvYaml(envText) : {};
			return {
				...base,
				stdio: {
					cmd: cmd.trim(),
					args: splitArgs(args),
					env,
					clear_env: clearEnv
				}
			};
		}
		// The URL field folds host, port, and path into one value. Until it is
		// edited, emit the original address so an edit replaces all of them.
		const target =
			network && url.trim() === networkUrl(network, targetKind(source))
				? { ...network }
				: { host: url.trim() || null };
		if (kind === 'sse') return { ...base, sse: target };
		if (kind === 'openapi')
			return { ...base, openapi: { ...target, schema: schemaFromSource(schemaValue, schemaMode) } };
		return { ...base, mcp: target };
	}

	function update(patch: Partial<McpServerForm>) {
		setForm(current => ({ ...current, ...patch }));
	}

	function safeTargetPreview() {
		try {
			return targetPreview();
		} catch {
			return null;
		}
	}

	function validTargetPreview() {
		try {
			setError(null);
			if (endpoint && !endpoint.startsWith('/'))
				throw new Error(tr('mcpTraffic.mcpServers.editor.endpointPathSlashError'));
			return targetPreview();
		} catch (err) {
			setError(
				err instanceof Error ? err.message : tr('mcpTraffic.mcpServers.editor.invalidConfig')
			);
			return null;
		}
	}

	function save() {
		if (!validTargetPreview()) return;
		props.onSave(resource, props.previousId);
	}

	return (
		<Drawer
			title={
				props.previousId
					? tr('mcpTraffic.mcpServers.editor.editTitle')
					: tr('mcpTraffic.mcpServers.editor.addTitle')
			}
			onClose={props.onCancel}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalMcpTarget'],
				value: () => merged.value ?? undefined,
				onChange: value => {
					setForm(formFrom(value as McpTarget));
					merged.reset(value);
				},
				empty: makeEmptyMcpTarget()
			}}
			dirty={
				JSON.stringify(form) !== JSON.stringify(initialForm) ||
				endpointText !== (props.initialEndpoint ?? '')
			}
			saving={props.saving}
			footer={requestClose => (
				<ConfigDiffSaveActions
					allowHybridWrite={props.allowHybridWrite}
					diffTitle={tr('mcpTraffic.mcpServers.editor.diffTitle')}
					saveLabel={tr('mcpTraffic.mcpServers.editor.saveServer')}
					saving={props.saving}
					onCancel={requestClose}
					onSave={save}
					beforeDiff={() => Boolean(validTargetPreview())}
					resourceDiff={{
						original: props.previousId ? { ...props.initial, endpoint: props.initialEndpoint } : {},
						modified: resource
					}}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="form-grid">
				<Field
					label={tr('mcpTraffic.mcpServers.editor.serverName')}
					path="name"
					tooltip={props.help.field<McpTarget>(
						'LocalMcpTarget',
						'name',
						tr('mcpTraffic.mcpServers.editor.serverNameTooltip')
					)}
				>
					<Input
						value={name}
						onChange={event => update({ name: event.target.value })}
						placeholder="weather"
					/>
				</Field>
				<Field
					label={tr('mcpTraffic.mcpServers.editor.endpoint')}
					path="endpoint"
					tooltip={props.help.field<McpEndpoint>(
						'LocalMcpEndpoint',
						'path',
						tr('mcpTraffic.mcpServers.editor.endpointTooltip')
					)}
				>
					<FreeformCombobox
						ariaLabel={tr('mcpTraffic.mcpServers.editor.endpoint')}
						value={endpointText}
						options={props.endpointOptions}
						onChange={setEndpointText}
						placeholder={tr('mcpTraffic.mcpServers.editor.endpointPlaceholder')}
					/>
				</Field>
			</div>
			<FieldGroup
				label={tr('mcpTraffic.mcpServers.transport')}
				tooltip={tr('mcpTraffic.mcpServers.editor.transportTooltip')}
			>
				<SegmentedControl
					ariaLabel={tr('mcpTraffic.mcpServers.transport')}
					value={kind}
					className="mcp-transport-control"
					options={targetKinds.map(value => ({
						value,
						label: transportLabel(value)
					}))}
					onChange={value =>
						update({
							kind: value,
							url:
								url.trim() ||
								(value === 'sse' ? 'http://localhost:3001/sse' : 'http://localhost:3001/mcp')
						})
					}
				/>
			</FieldGroup>

			{kind === 'stdio' ? (
				<>
					<Field
						label={tr('mcpTraffic.mcpServers.editor.command')}
						path="stdio.cmd"
						tooltip={props.help.field<McpTarget>(
							'LocalMcpTarget1',
							'stdio.cmd',
							tr('mcpTraffic.mcpServers.editor.commandTooltip')
						)}
					>
						<Input
							value={cmd}
							onChange={event => update({ cmd: event.target.value })}
							placeholder="npx"
						/>
					</Field>
					<Field
						label={tr('mcpTraffic.mcpServers.editor.arguments')}
						tooltip={props.help.field<McpTarget>(
							'LocalMcpTarget1',
							'stdio.args',
							tr('mcpTraffic.mcpServers.editor.argumentsTooltip')
						)}
					>
						<Input
							value={args}
							onChange={event => update({ args: event.target.value })}
							placeholder="-y @modelcontextprotocol/server-filesystem /tmp"
						/>
					</Field>
					<FieldGroup
						label={tr('mcpTraffic.mcpServers.editor.envYaml')}
						tooltip={props.help.field<McpTarget>(
							'LocalMcpTarget1',
							'stdio.env',
							tr('mcpTraffic.mcpServers.editor.envTooltip')
						)}
					>
						<MiniMonacoEditor
							language="yaml"
							value={envText}
							onChange={value => update({ envText: value })}
						/>
					</FieldGroup>
					<Checkbox
						className="toggle-row"
						checked={clearEnv}
						onChange={event => update({ clearEnv: event.target.checked })}
					>
						{tr('mcpTraffic.mcpServers.editor.clearEnv')}
					</Checkbox>
				</>
			) : (
				<>
					<Field
						label={tr('mcpTraffic.mcpServers.editor.url')}
						path={`${kind}.host`}
						tooltip={
							kind === 'sse'
								? props.help.field<McpTarget>(
										'LocalMcpTarget1',
										'sse.host',
										tr('mcpTraffic.mcpServers.editor.urlTooltip')
									)
								: kind === 'openapi'
									? props.help.field<McpTarget>(
											'LocalMcpTarget1',
											'openapi.host',
											tr('mcpTraffic.mcpServers.editor.urlTooltip')
										)
									: props.help.field<McpTarget>(
											'LocalMcpTarget1',
											'mcp.host',
											tr('mcpTraffic.mcpServers.editor.urlTooltip')
										)
						}
					>
						<Input
							value={url}
							onChange={event => update({ url: event.target.value })}
							placeholder={
								kind === 'sse' ? 'http://localhost:3001/sse' : 'http://localhost:3001/mcp'
							}
						/>
					</Field>
					{kind === 'openapi' ? (
						<>
							<FieldGroup
								label={tr('mcpTraffic.mcpServers.editor.schemaSource')}
								tooltip={props.help.field<McpTarget>(
									'LocalMcpTarget1',
									'openapi.schema',
									tr('mcpTraffic.mcpServers.editor.schemaSourceTooltip')
								)}
							>
								<SegmentedControl
									ariaLabel={tr('mcpTraffic.mcpServers.editor.schemaSource')}
									value={schemaMode}
									options={[
										{ value: 'url', label: tr('mcpTraffic.mcpServers.editor.url') },
										{ value: 'file', label: tr('mcpTraffic.mcpServers.editor.schemaSourceFile') },
										{
											value: 'inline',
											label: tr('mcpTraffic.mcpServers.editor.schemaSourceInline')
										}
									]}
									onChange={value => update({ schemaMode: value })}
								/>
							</FieldGroup>
							{schemaMode === 'inline' ? (
								<FieldGroup
									label={tr('mcpTraffic.mcpServers.editor.schema')}
									missing={!schemaValue.trim()}
									tooltip={props.help.field<McpTarget>(
										'LocalMcpTarget1',
										'openapi.schema',
										tr('mcpTraffic.mcpServers.editor.schemaInlineTooltip')
									)}
								>
									<MiniMonacoEditor
										language="yaml"
										value={schemaValue}
										onChange={value => update({ schemaValue: value })}
									/>
								</FieldGroup>
							) : (
								<Field
									label={tr('mcpTraffic.mcpServers.editor.schema')}
									missing={!schemaValue.trim()}
									tooltip={props.help.field<McpTarget>(
										'LocalMcpTarget1',
										'openapi.schema',
										schemaMode === 'file'
											? tr('mcpTraffic.mcpServers.editor.schemaFileTooltip')
											: tr('mcpTraffic.mcpServers.editor.schemaUrlTooltip')
									)}
								>
									<Input
										value={schemaValue}
										onChange={event => update({ schemaValue: event.target.value })}
										placeholder={
											schemaMode === 'file'
												? '/etc/agentgateway/openapi.yaml'
												: 'https://example.com/openapi.json'
										}
									/>
								</Field>
							)}
						</>
					) : null}
					{backendReference ? null : (
						<BackendPoliciesField
							help={props.help}
							value={policies}
							onChange={value => update({ policies: value as McpTarget['policies'] })}
						/>
					)}
				</>
			)}
			{error ? (
				<StatusBanner state="bad" title={tr('mcpTraffic.mcpServers.editor.invalidServer')}>
					{error}
				</StatusBanner>
			) : null}
		</Drawer>
	);
}

function targetKind(target: McpTarget): McpTargetKind {
	if ('sse' in target) return 'sse';
	if ('stdio' in target) return 'stdio';
	if ('openapi' in target) return 'openapi';
	return 'mcp';
}

function networkTarget(target: McpTarget) {
	if ('sse' in target) return target.sse;
	if ('mcp' in target) return target.mcp;
	if ('openapi' in target) return target.openapi;
	return undefined;
}

function targetEndpoint(target: McpTarget) {
	if ('stdio' in target) return stdioCommandLine(target.stdio);
	const network = networkTarget(target);
	if (!network) return tr('common.notAvailable');
	const host = network.host ?? 'localhost';
	const port = network.port ? `:${network.port}` : '';
	const path = network.path ?? '';
	return `${host}${port}${path}`;
}

function stdioCommandLine(stdio: { cmd: string; args?: string[] }) {
	const parts = [stdio.cmd, ...(stdio.args ?? [])].filter(part => part.trim());
	return parts.map(shellDisplayArg).join(' ');
}

function shellDisplayArg(value: string) {
	return /\s/.test(value) ? JSON.stringify(value) : value;
}

function targetWarnings(target: McpTarget) {
	const warnings: string[] = [];
	if (!target.name.trim()) warnings.push(tr('mcpTraffic.mcpServers.warnings.nameRequired'));
	if (target.name.includes(':')) warnings.push(tr('mcpTraffic.mcpServers.warnings.nameNoColon'));
	if ('stdio' in target && !target.stdio.cmd.trim())
		warnings.push(tr('mcpTraffic.mcpServers.warnings.commandRequired'));
	if (!('stdio' in target)) {
		const network = networkTarget(target);
		if (!network?.host) warnings.push(tr('mcpTraffic.mcpServers.warnings.urlRecommended'));
	}
	if (
		'openapi' in target &&
		!schemaSourceValue(target.openapi.schema, schemaSourceMode(target.openapi.schema)).trim()
	)
		warnings.push(tr('mcpTraffic.mcpServers.warnings.schemaRequired'));
	return warnings;
}

function splitArgs(value: string) {
	return value.trim() ? value.trim().split(/\s+/) : [];
}

function parseEnvYaml(value: string) {
	const parsed = parseYamlText(value);
	if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
		throw new Error(tr('mcpTraffic.mcpServers.editor.envMustBeMapping'));
	}
	return Object.fromEntries(Object.entries(parsed).map(([key, item]) => [key, String(item)]));
}

function transportLabel(kind: McpTargetKind) {
	if (kind === 'mcp') return tr('mcpTraffic.mcpServers.transports.mcp');
	if (kind === 'sse') return tr('mcpTraffic.mcpServers.transports.sse');
	if (kind === 'stdio') return tr('mcpTraffic.mcpServers.transports.stdio');
	return tr('mcpTraffic.mcpServers.transports.openapi');
}

function renderDeleteServerBody(serverId: string) {
	const { name, endpoint } = splitMcpResourceId(serverId);
	const marker = '\uE000';
	const text = endpoint
		? tr('mcpTraffic.mcpServers.deleteConfirmWithEndpointBody', { name: marker, endpoint })
		: tr('mcpTraffic.mcpServers.deleteConfirmBody', { name: marker });
	const [before, ...rest] = text.split(marker);
	if (!rest.length) return text;
	return (
		<>
			{before}
			<strong>{name}</strong>
			{rest.join(marker)}
		</>
	);
}

function networkUrl(network: ReturnType<typeof networkTarget>, kind: McpTargetKind) {
	if (!network) return kind === 'sse' ? 'http://localhost:3001/sse' : 'http://localhost:3001/mcp';
	if (network.host?.startsWith('http://') || network.host?.startsWith('https://'))
		return network.host;
	const host = network.host ?? 'localhost';
	const port = network.port ? `:${network.port}` : '';
	const path = network.path ?? (kind === 'openapi' ? '' : kind === 'sse' ? '/sse' : '/mcp');
	return `http://${host}${port}${path}`;
}

type SchemaSourceMode = 'file' | 'url' | 'inline';

function schemaSourceMode(value: unknown): SchemaSourceMode {
	if (value && typeof value === 'object' && 'file' in value) return 'file';
	if (value && typeof value === 'object' && 'url' in value) return 'url';
	if (typeof value === 'string') return 'inline';
	return 'url';
}

function schemaSourceValue(value: unknown, mode: SchemaSourceMode) {
	if (mode === 'file' && value && typeof value === 'object' && 'file' in value)
		return typeof value.file === 'string' ? value.file : '';
	if (mode === 'url' && value && typeof value === 'object' && 'url' in value)
		return typeof value.url === 'string' ? value.url : '';
	if (mode === 'inline' && typeof value === 'string') return value;
	return '';
}

function schemaFromSource(value: string, mode: SchemaSourceMode): unknown {
	const trimmed = value.trim();
	if (mode === 'file') return { file: trimmed };
	if (mode === 'url') return { url: trimmed };
	return value;
}
