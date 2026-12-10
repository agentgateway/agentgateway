import { Button, Modal } from 'antd';
import { Bot, Network, Server, Settings } from 'lucide-react';
import type { ReactNode } from 'react';
import { useEffect, useMemo, useState } from 'react';

import type { ConfigResource, LlmSettingsResource } from '@/api/configResourcesApi';
import type { RuntimeEndpoint } from '@/api/runtimeApi';
import { ButtonLink, PageHeader, StatusBanner } from '@/components/Primitives';
import { configWarnings, llmSettingsFields, mcpSettingsFields } from '@/config';
import {
	runtimeConfigError,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useEnableSurface,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
import { tr, translateBackendError } from '@/i18n';
import { mcpTargetEndpoints } from '@/mcp';
import { McpSettingsDrawer } from '@/pages/McpServers';
import { applyLlmSettings, LlmSettingsDrawer } from '@/pages/models/LlmSettingsDrawer';
import { ReadonlyModeBanner, TrafficDumpOverview } from '@/pages/traffic/TrafficConfigDumpPanel';
import { useSchemaHelp } from '@/schemaHelp';
import { trafficGatewayMap, trafficStats } from '@/traffic';
import type { GatewayConfig, LlmApiKeyPolicy } from '@/types';

const uiAuthPolicyKeys = ['oidc', 'jwtAuth', 'extAuthz', 'basicAuth', 'apiKey', 'authorization'];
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
	const llmPolicyQuery = useConfigResourcesByKind('llm.policy', { enabled });
	const llmSettingsQuery = useConfigResourcesByKind('llm.settings', { enabled });
	const mcpTargetQuery = useConfigResourcesByKind('mcp.target', { enabled });
	const mcpSettingsQuery = useConfigResourcesByKind('mcp.settings', { enabled });
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway', { enabled });
	const routeQuery = useConfigResourcesByKind('traffic.route', { enabled });
	const tcpRouteQuery = useConfigResourcesByKind('traffic.tcpRoute', { enabled });
	const uiPolicyQuery = useConfigResourcesByKind('ui.policy', { enabled });
	const queries = [
		runtime,
		rawConfig,
		modelQuery,
		virtualModelQuery,
		providerQuery,
		llmPolicyQuery,
		llmSettingsQuery,
		mcpTargetQuery,
		mcpSettingsQuery,
		gatewayQuery,
		routeQuery,
		tcpRouteQuery,
		uiPolicyQuery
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
	const warnings = configWarnings(
		models,
		llmPolicyQuery.data?.resources.find(resource => resource.id === 'apiKey')?.value as
			| LlmApiKeyPolicy
			| undefined,
		mcpEndpoints
	);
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
	const uiPolicies = uiPolicyQuery.data?.resources;
	// Unknown while the UI policies are hidden.
	const uiGatewayNeedsAuthWarning = Boolean(
		uiGateway &&
			uiPolicies &&
			!uiPolicies.some(policy => policy.value && uiAuthPolicyKeys.includes(policy.id))
	);
	const callableModels = models.length + virtualModels.length;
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
	const anySurfaceEnabled = hasLlm || hasMcp || hasTraffic || locallyEnabled.size > 0;

	// Traffic that is only the `default` gateway the UI is served on is the startup scaffold.
	const defaultUiGatewayScaffold =
		uiGateway === 'default' &&
		!hasBinds &&
		!routes.length &&
		!tcpRoutes.length &&
		Object.keys(gateways).join() === 'default';

	useEffect(() => {
		if (!runtimeConfig || pageDataLoading || pageDataError || startupEvaluated) return;
		setStartupFlow(!hasLlm && !hasMcp && (!hasTraffic || defaultUiGatewayScaffold));
		setStartupEvaluated(true);
	}, [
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
				<StatusBanner state="loading" title={tr('home.loadingConfig')} />
			</div>
		);
	}

	if (dumpMode) {
		return (
			<div className="page-stack">
				<PageHeader title={tr('home.title')} />
				<ReadonlyModeBanner />
				<TrafficDumpOverview dump={mode.data?.dump} />
			</div>
		);
	}

	const enableOrUpdateError = enable.error?.message ?? update.error?.message;
	const modalSaveError = update.error?.message ?? upsertResource.error?.message ?? null;

	if (showStartup) {
		return (
			<Modal
				open
				className="startup-modal"
				width={560}
				closable={false}
				title={<h2>{tr('home.startup.welcome')}</h2>}
				onCancel={() => setStartupFlow(false)}
				footer={
					anySurfaceEnabled ? (
						<Button type="primary" onClick={() => setStartupFlow(false)}>
							{tr('home.startup.continue')}
						</Button>
					) : (
						<Button onClick={() => setStartupFlow(false)}>{tr('home.startup.skipSetup')}</Button>
					)
				}
			>
				<p className="startup-intro">{tr('home.startup.intro')}</p>

				{pageDataError ? (
					<StatusBanner state="bad" title={tr('home.configApiUnavailable')}>
						{translateBackendError(pageDataError.message)}
					</StatusBanner>
				) : null}
				{enable.isError || update.isError ? (
					<StatusBanner state="bad" title={tr('common.saveFailed')}>
						{enableOrUpdateError ? translateBackendError(enableOrUpdateError) : null}
					</StatusBanner>
				) : null}

				<div className="startup-chip-grid">
					<StartupChip
						enableLabel={tr('home.surfaces.llmEnable')}
						enabledLabel={tr('home.surfaces.llmEnabled')}
						description={tr('home.startup.llmDescription')}
						enabled={hasLlm || locallyEnabled.has('llm')}
						disabled={enable.isPending || update.isPending}
						icon={<Bot size={24} />}
						onClick={() => void enableSurface('llm')}
					/>
					<StartupChip
						enableLabel={tr('home.surfaces.mcpEnable')}
						enabledLabel={tr('home.surfaces.mcpEnabled')}
						description={tr('home.startup.mcpDescription')}
						enabled={hasMcp || locallyEnabled.has('mcp')}
						disabled={enable.isPending || update.isPending}
						icon={<Server size={24} />}
						onClick={() => void enableSurface('mcp')}
					/>
					<StartupChip
						enableLabel={tr('home.surfaces.trafficEnable')}
						enabledLabel={tr('home.surfaces.trafficEnabled')}
						description={tr('home.startup.trafficDescription')}
						enabled={hasTraffic || locallyEnabled.has('apis')}
						disabled={enable.isPending || update.isPending}
						icon={<Network size={24} />}
						onClick={() => void enableSurface('apis')}
					/>
				</div>
			</Modal>
		);
	}

	return (
		<div className="page-stack">
			<PageHeader title={tr('home.title')} />

			{enable.isError || update.isError ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{enableOrUpdateError ? translateBackendError(enableOrUpdateError) : null}
				</StatusBanner>
			) : null}

			{pageDataLoading ? (
				<StatusBanner state="loading" title={tr('home.loadingConfig')} />
			) : pageDataError ? (
				<StatusBanner state="bad" title={tr('home.configApiUnavailable')}>
					{translateBackendError(pageDataError.message)}
				</StatusBanner>
			) : warnings.length ? (
				<StatusBanner state="warn" title={tr('home.warningCount', { count: warnings.length })}>
					<ul className="banner-warning-list">
						{warnings.map(({ message, docsUrl }) => (
							<li key={message}>
								{message}{' '}
								{docsUrl && (
									<a href={docsUrl} target="_blank" rel="noreferrer">
										{tr('home.docs')}
									</a>
								)}
							</li>
						))}
					</ul>
				</StatusBanner>
			) : null}
			{uiGatewayNeedsAuthWarning ? (
				<StatusBanner
					state="warn"
					title={tr('home.uiExposedTitle')}
					action={<ButtonLink to="/settings/ui">{tr('home.configureUiPolicies')}</ButtonLink>}
				>
					{tr('home.uiExposedBody')}
				</StatusBanner>
			) : null}

			{pageDataError ? null : (
				<section className="surface-overview-list" aria-label={tr('home.gatewaySurfaces')}>
					<SurfaceRow
						title={tr('nav.llm')}
						enableLabel={tr('home.surfaces.llmEnable')}
						icon={<Bot size={18} />}
						enabled={hasLlm}
						disabled={enable.isPending || update.isPending}
						onEnable={() => void enableSurface('llm')}
						setupNeeded={callableModels === 0}
						setupText={tr('home.surfaces.llmSetupText')}
						setupTo="/llm/models"
						setupHash="add=model"
						setupLabel={tr('home.surfaces.llmSetupLabel')}
						overview={[
							tr('home.counts.model', { count: models.length }),
							tr('home.counts.virtualModel', { count: virtualModels.length }),
							tr('home.counts.sharedProvider', { count: providers.length }),
							surfaceEndpointLabel(llmSettings.merged.gateways, endpoints?.llm, defaultGatewayPort)
						]}
						actions={
							<Button
								icon={<Settings size={16} />}
								disabled={enable.isPending || update.isPending}
								onClick={() => setLlmSettingsOpen(true)}
							>
								{tr('nav.settings')}
							</Button>
						}
					/>
					<SurfaceRow
						title={tr('nav.mcp')}
						enableLabel={tr('home.surfaces.mcpEnable')}
						icon={<Server size={18} />}
						enabled={hasMcp}
						disabled={enable.isPending || update.isPending}
						onEnable={() => void enableSurface('mcp')}
						setupNeeded={mcpServers.length === 0}
						setupText={tr('home.surfaces.mcpSetupText')}
						setupTo="/mcp/servers"
						setupLabel={tr('home.surfaces.mcpSetupLabel')}
						overview={[
							tr('home.counts.configuredServer', { count: mcpServers.length }),
							surfaceEndpointLabel(mcpSettings.merged.gateways, endpoints?.mcp, defaultGatewayPort)
						]}
						actions={
							<Button
								icon={<Settings size={16} />}
								disabled={enable.isPending || update.isPending}
								onClick={() => setMcpSettingsOpen(true)}
							>
								{tr('nav.settings')}
							</Button>
						}
					/>
					<SurfaceRow
						title={tr('nav.traffic')}
						enableLabel={tr('home.surfaces.trafficEnable')}
						icon={<Network size={18} />}
						enabled={hasTraffic}
						disabled={enable.isPending || update.isPending}
						onEnable={() => void enableSurface('apis')}
						setupNeeded={hasBinds ? traffic.listeners === 0 : traffic.gateways === 0}
						setupText={
							hasBinds
								? tr('home.surfaces.trafficListenersSetupText')
								: tr('home.surfaces.trafficGatewaysSetupText')
						}
						setupTo={hasBinds ? '/traffic/listeners' : '/traffic/gateways'}
						setupLabel={
							hasBinds
								? tr('home.surfaces.trafficListenersSetupLabel')
								: tr('home.surfaces.trafficGatewaysSetupLabel')
						}
						overview={
							hasBinds
								? [
										tr('home.counts.bind', { count: traffic.binds }),
										tr('home.counts.listener', { count: traffic.listeners }),
										tr('home.counts.route', { count: traffic.httpRoutes + traffic.tcpRoutes })
									]
								: [
										tr('home.counts.gateway', { count: traffic.gateways }),
										tr('home.counts.route', { count: traffic.httpRoutes })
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
					saveError={modalSaveError ? translateBackendError(modalSaveError) : null}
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
					saveError={modalSaveError ? translateBackendError(modalSaveError) : null}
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
	if (gateways?.length)
		return tr('home.endpointGateway', { gateways: [gateways].flat().join(', ') });
	const port = endpoint?.kind === 'listener' ? endpoint.port : defaultGatewayPort;
	return endpoint && port != null
		? tr('components.gatewayBinding.portNumber', { port })
		: undefined;
}

function firstGatewayRef(gateways: string | string[] | undefined) {
	return Array.isArray(gateways) ? gateways[0] : gateways;
}

/** The shared (`default`) settings from the file and the database; file fields win. */
function settingsBySource<K extends 'llm.settings' | 'mcp.settings'>(
	resources: ConfigResource<K>[] | undefined
) {
	const shared = (resources ?? []).filter(resource => resource.id === 'default');
	const file = shared.find(resource => resource.source === 'file')?.value;
	const database = shared.find(resource => resource.source === 'database')?.value;
	return { file, merged: { ...database, ...file } };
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
	enableLabel: string;
	enabled: boolean;
	enabledLabel: string;
	icon: ReactNode;
	onClick: () => void;
}) {
	return (
		<Button
			className={props.enabled ? 'startup-chip enabled' : 'startup-chip'}
			disabled={props.disabled || props.enabled}
			onClick={props.onClick}
		>
			{props.icon}
			<strong>{props.enabled ? props.enabledLabel : props.enableLabel}</strong>
			<span>{props.description}</span>
		</Button>
	);
}

function SurfaceRow(props: {
	disabled: boolean;
	enableLabel: string;
	enabled: boolean;
	icon: ReactNode;
	actions?: ReactNode;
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
					{props.enableLabel}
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
				{props.setupNeeded ? null : props.actions}
				<ButtonLink color="primary" variant="solid" to={props.setupTo} hash={props.setupHash}>
					{props.setupLabel}
				</ButtonLink>
			</div>
		</div>
	);
}
