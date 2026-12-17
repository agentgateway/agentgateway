import { Button, Modal } from 'antd';
import { Bot, Network, Server, Settings } from 'lucide-react';
import type { ReactNode } from 'react';
import { useEffect, useMemo, useState } from 'react';

import { type LlmSettingsResource, settingsBySource } from '@/api/configResourcesApi';
import type { RuntimeEndpoint } from '@/api/runtimeApi';
import { ButtonLink, PageHeader, StatusBanner } from '@/components/Primitives';
import { configWarnings, llmSettingsFields, mcpSettingsFields } from '@/config';
import {
	runtimeConfigError,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useCreateModels,
	useEnableSurface,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
import { mcpTargetEndpoints } from '@/mcp';
import { McpSettingsDrawer } from '@/pages/McpServers';
import { applyLlmSettings, LlmSettingsDrawer } from '@/pages/models/LlmSettingsDrawer';
import { useStartupModels } from '@/pages/StartupModels';
import { ReadonlyModeBanner, TrafficDumpOverview } from '@/pages/traffic/TrafficConfigDumpPanel';
import { useSchemaHelp } from '@/schemaHelp';
import { trafficGatewayMap, trafficStats } from '@/traffic';
import type { GatewayConfig } from '@/types';
import { featureAccess, useAuthentication } from '@/useAuthentication';

export function HomePage() {
	const mode = useConfigDumpMode();
	const dumpMode = mode.data?.mode === 'dump';
	const enabled = Boolean(mode.data && mode.data.mode !== 'dump');
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const runtimeConfig = runtime.data?.config;
	const rawConfig = useRawGatewayConfig({ enabled });
	const modelQuery = useConfigResourcesByKind('llm.model', { enabled });
	const virtualModelQuery = useConfigResourcesByKind('llm.virtualModel', { enabled });
	const providerQuery = useConfigResourcesByKind('llm.provider', { enabled });
	const llmSettingsQuery = useConfigResourcesByKind('llm.settings', { enabled });
	const mcpTargetQuery = useConfigResourcesByKind('mcp.target', { enabled });
	const mcpSettingsQuery = useConfigResourcesByKind('mcp.settings', { enabled });
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway', { enabled });
	const routeQuery = useConfigResourcesByKind('traffic.route', { enabled });
	const tcpRouteQuery = useConfigResourcesByKind('traffic.tcpRoute', { enabled });
	const queries = [
		runtime,
		rawConfig,
		modelQuery,
		virtualModelQuery,
		providerQuery,
		llmSettingsQuery,
		mcpTargetQuery,
		mcpSettingsQuery,
		gatewayQuery,
		routeQuery,
		tcpRouteQuery
	];
	const pageDataLoading = queries.some(query => query.isLoading);
	const pageDataError =
		queries.find(query => query.error)?.error ?? runtimeConfigError(runtime.data);
	const models = modelQuery.data?.resources.map(resource => resource.value) ?? [];
	const virtualModels = virtualModelQuery.data?.resources ?? [];
	const providers = providerQuery.data?.resources ?? [];
	const mcpEndpoints = mcpTargetEndpoints(mcpTargetQuery.data?.resources);
	const gateways = useMemo(
		() => trafficGatewayMap(gatewayQuery.data?.resources),
		[gatewayQuery.data]
	);
	const llmSettings = settingsBySource(llmSettingsQuery.data?.resources);
	const mcpSettings = settingsBySource(mcpSettingsQuery.data?.resources);
	const warnings = configWarnings(models, mcpEndpoints);
	const authentication = useAuthentication();
	const openFeatures =
		authentication.unavailable || authentication.loading
			? []
			: authentication.features
					.filter(feature => {
						const { all, any, mixed, authorization } = featureAccess(feature);
						return !all.length && !any.length && !mixed && !authorization;
					})
					.map(feature => feature.key.toUpperCase());
	const uiGateway =
		firstGatewayRef(rawConfig.data?.ui?.gateways) ??
		(runtimeConfig?.ui && gateways.default ? 'default' : undefined);
	const update = useUpdateConfig();
	const enable = useEnableSurface();
	const upsertResource = useUpsertConfigResource();
	const help = useSchemaHelp();
	const [locallyEnabled, setLocallyEnabled] = useState<Set<StartupSurface>>(() => new Set());
	const hasLlm = Boolean(runtimeConfig?.llm);
	const hasMcp = Boolean(runtimeConfig?.mcp);
	const hasTraffic = Boolean(runtimeConfig?.traffic);
	const hasBinds = Boolean(runtimeConfig?.binds);
	const routes = routeQuery.data?.resources ?? [];
	const tcpRoutes = tcpRouteQuery.data?.resources ?? [];
	const mcpServers = mcpEndpoints.flatMap(endpoint => endpoint.targets);
	const fileOwnedLlmSettings = fileOwnedFields(llmSettingsFields, hybrid, llmSettings.file);
	const fileOwnedMcpSettings = fileOwnedFields(mcpSettingsFields, hybrid, mcpSettings.file);
	const callableModels = models.length + virtualModels.length;
	// A hidden list is unknown, not empty: it must not prompt the user to set the surface up.
	// Either model list hidden means models may exist.
	const modelsUnknown = modelQuery.forbidden || virtualModelQuery.forbidden;
	const mcpServersHidden = mcpTargetQuery.forbidden;
	const gatewaysHidden = gatewayQuery.forbidden;
	const endpoints = runtimeConfig?.endpoints;
	const defaultGatewayPort = gateways.default?.port;
	const traffic = trafficStats({
		binds: rawConfig.data?.binds,
		gateways,
		routes: routes.map(resource => resource.value),
		tcpRoutes: tcpRoutes.map(resource => resource.value)
	} as GatewayConfig);
	const [startupEvaluated, setStartupEvaluated] = useState(false);
	const [startupFlow, setStartupFlow] = useState(false);
	const [llmSettingsOpen, setLlmSettingsOpen] = useState(false);
	const [mcpSettingsOpen, setMcpSettingsOpen] = useState(false);
	const showStartup = Boolean(runtimeConfig && startupFlow);
	const startup = useStartupModels(
		showStartup && (hasLlm || locallyEnabled.has('llm')) ? runtime.data?.modelHints : undefined
	);
	const createModels = useCreateModels();
	const anySurfaceEnabled = hasLlm || hasMcp || hasTraffic || locallyEnabled.size > 0;

	// Traffic that is only the `default` gateway the UI is served on is the startup scaffold.
	const defaultUiGatewayScaffold =
		uiGateway === 'default' &&
		!hasBinds &&
		!routes.length &&
		!tcpRoutes.length &&
		Object.keys(gateways).join() === 'default';

	useEffect(() => {
		if (!enabled || !runtimeConfig || pageDataLoading || pageDataError || startupEvaluated) return;
		setStartupFlow(!hasLlm && !hasMcp && (!hasTraffic || defaultUiGatewayScaffold));
		setStartupEvaluated(true);
	}, [
		enabled,
		runtimeConfig,
		pageDataError,
		pageDataLoading,
		hasLlm,
		hasMcp,
		hasTraffic,
		defaultUiGatewayScaffold,
		startupEvaluated
	]);

	async function enableSurface(surface: StartupSurface) {
		try {
			await enable.mutateAsync({
				surface: surface === 'apis' ? 'traffic' : surface
			});
			setLocallyEnabled(current => new Set(current).add(surface));
		} catch {
			// The enable mutation exposes the save error.
		}
	}

	if (mode.isLoading || (!dumpMode && pageDataLoading)) {
		return (
			<div className="page-stack">
				<StatusBanner state="loading" title="Loading gateway configuration" />
			</div>
		);
	}

	if (dumpMode) {
		return (
			<div className="page-stack">
				<PageHeader title="Gateway Overview" />
				<ReadonlyModeBanner />
				<TrafficDumpOverview dump={mode.data?.dump} />
			</div>
		);
	}

	if (showStartup) {
		return (
			<Modal
				open
				className="startup-modal"
				width={560}
				closable={false}
				title={<h2>Welcome to Agentgateway</h2>}
				onCancel={() => {
					if (!createModels.isPending) setStartupFlow(false);
				}}
				footer={
					anySurfaceEnabled ? (
						<Button
							type="primary"
							disabled={startup.incomplete || enable.isPending}
							loading={createModels.isPending}
							onClick={() => {
								if (!startup.models.length) setStartupFlow(false);
								else
									createModels.mutate(startup.models, { onSuccess: () => setStartupFlow(false) });
							}}
						>
							Continue
						</Button>
					) : (
						<Button onClick={() => setStartupFlow(false)}>Skip setup</Button>
					)
				}
			>
				<p className="startup-intro">
					Choose what this gateway will serve. Anything skipped can be enabled later.
				</p>

				{pageDataError ? (
					<StatusBanner state="bad" title="Configuration API unavailable">
						{pageDataError.message}
					</StatusBanner>
				) : null}
				{createModels.isError ? (
					<StatusBanner state="bad" title="Could not add models">
						{createModels.error.message}
					</StatusBanner>
				) : null}
				{enable.isError || update.isError ? (
					<StatusBanner state="bad" title="Save failed">
						{enable.error?.message ?? update.error?.message}
					</StatusBanner>
				) : null}

				<div className="startup-chip-grid">
					<StartupChip
						label="LLM"
						description="Models, providers, and routing."
						enabled={hasLlm || locallyEnabled.has('llm')}
						disabled={enable.isPending || update.isPending || createModels.isPending}
						icon={<Bot size={24} />}
						onClick={() => void enableSurface('llm')}
					/>
					{startup.picker}
					<StartupChip
						label="MCP"
						description="MCP servers and tools."
						enabled={hasMcp || locallyEnabled.has('mcp')}
						disabled={enable.isPending || update.isPending || createModels.isPending}
						icon={<Server size={24} />}
						onClick={() => void enableSurface('mcp')}
					/>
					<StartupChip
						label="Traffic"
						description="HTTP and TCP routes and backends."
						enabled={hasTraffic || locallyEnabled.has('apis')}
						disabled={enable.isPending || update.isPending || createModels.isPending}
						icon={<Network size={24} />}
						onClick={() => void enableSurface('apis')}
					/>
				</div>
			</Modal>
		);
	}

	return (
		<div className="page-stack">
			<PageHeader title="Gateway Overview" />

			{enable.isError || update.isError ? (
				<StatusBanner state="bad" title="Save failed">
					{enable.error?.message ?? update.error?.message}
				</StatusBanner>
			) : null}

			{pageDataLoading ? (
				<StatusBanner state="loading" title="Loading gateway configuration" />
			) : pageDataError ? (
				<StatusBanner state="bad" title="Configuration API unavailable">
					{pageDataError.message}
				</StatusBanner>
			) : warnings.length ? (
				<StatusBanner
					state="warn"
					title={`${warnings.length} warning${warnings.length === 1 ? '' : 's'}`}
				>
					<ul className="banner-warning-list">
						{warnings.map(({ message, docsUrl }) => (
							<li key={message}>
								{message}{' '}
								{docsUrl && (
									<a href={docsUrl} target="_blank" rel="noreferrer">
										Docs
									</a>
								)}
							</li>
						))}
					</ul>
				</StatusBanner>
			) : null}
			{openFeatures.length ? (
				<StatusBanner
					state="warn"
					title={`${openFeatures.join(' and ')} ${openFeatures.length === 1 ? 'does' : 'do'} not require sign-in`}
					action={<ButtonLink to="/access/authentication">Configure authentication</ButtonLink>}
				/>
			) : null}

			{pageDataError ? null : (
				<section className="surface-overview-list" aria-label="Gateway surfaces">
					<SurfaceRow
						title="LLM"
						icon={<Bot size={18} />}
						enabled={hasLlm}
						disabled={enable.isPending || update.isPending}
						onEnable={() => void enableSurface('llm')}
						setupNeeded={!modelsUnknown && callableModels === 0}
						setupText="Add a model before LLM traffic can be served."
						setupTo="/llm/models"
						setupHash="add=model"
						setupLabel="Set up models"
						manageLabel="Manage models"
						overview={[
							countLabel(models.length, 'model', 'models', modelQuery.forbidden),
							countLabel(
								virtualModels.length,
								'virtual model',
								'virtual models',
								virtualModelQuery.forbidden
							),
							countLabel(
								providers.length,
								'shared provider',
								'shared providers',
								providerQuery.forbidden
							),
							surfaceEndpointLabel(llmSettings.merged.gateways, endpoints?.llm, defaultGatewayPort)
						]}
						actions={
							<Button
								icon={<Settings size={16} />}
								disabled={enable.isPending || update.isPending}
								onClick={() => setLlmSettingsOpen(true)}
							>
								Settings
							</Button>
						}
					/>
					<SurfaceRow
						title="MCP"
						icon={<Server size={18} />}
						enabled={hasMcp}
						disabled={enable.isPending || update.isPending}
						onEnable={() => void enableSurface('mcp')}
						setupNeeded={!mcpServersHidden && mcpServers.length === 0}
						setupText="Add an MCP target before tools are available."
						setupTo="/mcp/servers"
						setupLabel="Set up servers"
						manageLabel="Manage servers"
						overview={[
							countLabel(
								mcpServers.length,
								'configured server',
								'configured servers',
								mcpServersHidden
							),
							surfaceEndpointLabel(mcpSettings.merged.gateways, endpoints?.mcp, defaultGatewayPort)
						]}
						actions={
							<Button
								icon={<Settings size={16} />}
								disabled={enable.isPending || update.isPending}
								onClick={() => setMcpSettingsOpen(true)}
							>
								Settings
							</Button>
						}
					/>
					<SurfaceRow
						title="Traffic"
						icon={<Network size={18} />}
						enabled={hasTraffic}
						disabled={enable.isPending || update.isPending}
						onEnable={() => void enableSurface('apis')}
						setupNeeded={
							hasBinds ? traffic.listeners === 0 : !gatewaysHidden && traffic.gateways === 0
						}
						setupText={
							hasBinds
								? 'Add a listener before HTTP or TCP traffic can be served.'
								: 'Add a gateway before HTTP traffic can be served.'
						}
						setupTo={hasBinds ? '/traffic/listeners' : '/traffic/gateways'}
						setupLabel={hasBinds ? 'Set up listeners' : 'Set up gateways'}
						manageLabel={hasBinds ? 'Manage listeners' : 'Manage gateways'}
						overview={
							hasBinds
								? [
										`${traffic.binds} ${traffic.binds === 1 ? 'bind' : 'binds'}`,
										`${traffic.listeners} ${traffic.listeners === 1 ? 'listener' : 'listeners'}`,
										countLabel(
											traffic.httpRoutes + traffic.tcpRoutes,
											'route',
											'routes',
											routeQuery.forbidden && tcpRouteQuery.forbidden
										)
									]
								: [
										countLabel(traffic.gateways, 'gateway', 'gateways', gatewaysHidden),
										countLabel(traffic.httpRoutes, 'route', 'routes', routeQuery.forbidden)
									]
						}
					/>
				</section>
			)}
			{llmSettingsOpen ? (
				<LlmSettingsDrawer
					config={hybrid ? { gateways } : rawConfig.data}
					llm={llmSettings.merged}
					databaseBacked={hybrid}
					readOnlyFields={fileOwnedLlmSettings}
					help={help}
					saving={update.isPending || upsertResource.isPending}
					saveError={update.error?.message ?? upsertResource.error?.message ?? null}
					onClose={() => setLlmSettingsOpen(false)}
					onSave={settings => {
						const onSuccess = () => setLlmSettingsOpen(false);
						if (hybrid) {
							upsertResource.mutate(
								{ kind: 'llm.settings', value: settings as LlmSettingsResource },
								{ onSuccess }
							);
						} else {
							update.mutate(
								next => {
									applyLlmSettings(next, settings);
								},
								{ onSuccess }
							);
						}
					}}
				/>
			) : null}
			{mcpSettingsOpen ? (
				<McpSettingsDrawer
					config={{ gateways }}
					mcp={mcpSettings.merged}
					readOnlyFields={fileOwnedMcpSettings}
					help={help}
					saving={update.isPending || upsertResource.isPending}
					saveError={update.error?.message ?? upsertResource.error?.message ?? null}
					onClose={() => setMcpSettingsOpen(false)}
					onSave={value => {
						upsertResource.mutate(
							{ kind: 'mcp.settings', value },
							{ onSuccess: () => setMcpSettingsOpen(false) }
						);
					}}
				/>
			) : null}
		</div>
	);
}

// Without explicit gateways, the runtime knows where the surface landed. It can only share the
// UI's listener through the implicit default gateway.
function surfaceEndpointLabel(
	gateways: string | string[] | undefined,
	endpoint: RuntimeEndpoint | undefined,
	defaultGatewayPort: number | null | undefined
) {
	if (gateways?.length) return `Gateway ${[gateways].flat().join(', ')}`;
	const port = endpoint?.kind === 'listener' ? endpoint.port : defaultGatewayPort;
	return endpoint && port != null ? `Port ${port}` : undefined;
}

function firstGatewayRef(gateways: string | string[] | undefined) {
	return Array.isArray(gateways) ? gateways[0] : gateways;
}

function fileOwnedFields(
	fields: readonly string[],
	hybrid: boolean,
	file: object | undefined
): ReadonlySet<string> {
	if (!hybrid) return new Set();
	return new Set(fields.filter(field => Object.hasOwn(file ?? {}, field)));
}

type StartupSurface = 'llm' | 'mcp' | 'apis';

function StartupChip(props: {
	description: string;
	disabled: boolean;
	enabled: boolean;
	icon: ReactNode;
	label: string;
	onClick: () => void;
}) {
	return (
		<Button
			className={props.enabled ? 'startup-chip enabled' : 'startup-chip'}
			disabled={props.disabled || props.enabled}
			onClick={props.onClick}
		>
			{props.icon}
			<strong>{props.enabled ? `${props.label} enabled` : `Enable ${props.label}`}</strong>
			<span>{props.description}</span>
		</Button>
	);
}

function countLabel(count: number, singular: string, plural: string, hidden: boolean) {
	return hidden ? `${plural} hidden` : `${count} ${count === 1 ? singular : plural}`;
}

function SurfaceRow(props: {
	disabled: boolean;
	enabled: boolean;
	icon: ReactNode;
	actions?: ReactNode;
	manageLabel: string;
	onEnable: () => void;
	overview: Array<string | undefined>;
	setupLabel: string;
	setupNeeded: boolean;
	setupText: string;
	setupHash?: string;
	setupTo: string;
	title: string;
}) {
	if (!props.enabled) {
		return (
			<div className="surface-row compact">
				<div className="surface-row-title">
					{props.icon}
					<strong>{props.title}</strong>
				</div>
				<Button disabled={props.disabled} onClick={props.onEnable}>
					Enable {props.title}
				</Button>
			</div>
		);
	}

	return (
		<div className={props.setupNeeded ? 'surface-row needs-setup' : 'surface-row'}>
			<div className="surface-row-main">
				<div className="surface-row-title">
					{props.icon}
					<strong>{props.title}</strong>
				</div>
				{props.setupNeeded ? (
					<p>{props.setupText}</p>
				) : (
					<div className="surface-metrics">
						{props.overview.filter(Boolean).map(item => (
							<span key={item}>{item}</span>
						))}
					</div>
				)}
			</div>
			<div className="surface-row-actions">
				{props.setupNeeded ? (
					<ButtonLink color="primary" variant="solid" to={props.setupTo} hash={props.setupHash}>
						{props.setupLabel}
					</ButtonLink>
				) : (
					<>
						{props.actions}
						<ButtonLink to={props.setupTo}>{props.manageLabel}</ButtonLink>
					</>
				)}
			</div>
		</div>
	);
}
