import { Button } from 'antd';
import { BookOpen, Bot, Network, Server, Settings } from 'lucide-react';
import type { ReactNode } from 'react';
import { useMemo, useState } from 'react';

import type { ConfigResource, LlmSettingsResource } from '@/api/configResourcesApi';
import type { RuntimeEndpoint } from '@/api/runtimeApi';
import { FlowMenu, useFlow, useSuggestions } from '@/components/FlowMenu';
import { ButtonLink, PageHeader, StatusBanner } from '@/components/Primitives';
import { configWarnings, llmSettingsFields, mcpSettingsFields } from '@/config';
import {
	runtimeConfigError,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig,
	useUpsertConfigResource
} from '@/hooks';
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
	const readOnly = runtime.data?.ui.configStoreMode === 'readOnly';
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
	const flow = useFlow(enabled);
	const [showSuggestions] = useSuggestions();
	const { enable, open } = flow;
	const upsertResource = useUpsertConfigResource();
	const help = useSchemaHelp();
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
	const [llmSettingsOpen, setLlmSettingsOpen] = useState(false);
	const [mcpSettingsOpen, setMcpSettingsOpen] = useState(false);

	// Traffic that is only the `default` gateway the UI is served on is the startup scaffold.
	const defaultUiGatewayScaffold =
		uiGateway === 'default' &&
		!hasBinds &&
		!routes.length &&
		!tcpRoutes.length &&
		Object.keys(gateways).join() === 'default';
	const firstRun = !readOnly && !hasLlm && !hasMcp && (!hasTraffic || defaultUiGatewayScaffold);
	// With suggestions off, the surface rows keep their own buttons.
	const goalsShown = flow.available && showSuggestions && !readOnly && !pageDataError;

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

	return (
		<div className="page-stack">
			{firstRun ? (
				<PageHeader
					title="Welcome to Agentgateway"
					description="Pick what to set up first. You can add the rest later."
				/>
			) : (
				<PageHeader title="Gateway Overview" />
			)}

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
			{uiGatewayNeedsAuthWarning ? (
				<StatusBanner
					state="warn"
					title="UI is exposed without authentication"
					action={<ButtonLink to="/settings/ui">Configure UI policies</ButtonLink>}
				>
					Unauthenticated users can access the UI; consider adding authentication or authorization
					policies to secure the UI.
				</StatusBanner>
			) : null}

			{goalsShown ? <FlowMenu compact={!firstRun} flow={flow} /> : null}
			{pageDataError ? null : (
				<section className="surface-overview-list" aria-label="Gateway surfaces">
					<SurfaceRow
						title="LLM"
						icon={<Bot size={18} />}
						enabled={hasLlm}
						disabled={enable.isPending || update.isPending}
						quiet={firstRun && goalsShown}
						onEnable={() => void open('llm', { to: '/llm/models', hash: 'add=model' })}
						description="Send requests to any model through one endpoint."
						docs="documentation/quickstart/llm/"
						setupNeeded={!modelsUnknown && callableModels === 0}
						setupText="Add a model before LLM traffic can be served."
						setupTo="/llm/models"
						setupHash="add=model"
						setupLabel="Add a model"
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
						quiet={firstRun && goalsShown}
						onEnable={() => void open('mcp', { to: '/mcp/servers', search: { server: 'new' } })}
						description="Serve tools from your MCP servers on one endpoint."
						docs="documentation/quickstart/mcp/"
						setupNeeded={!mcpServersHidden && mcpServers.length === 0}
						setupText="Add an MCP target before tools are available."
						setupTo="/mcp/servers"
						setupSearch={{ server: 'new' }}
						setupLabel="Add an MCP server"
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
						quiet={firstRun && goalsShown}
						onEnable={() => void open('traffic', { to: '/traffic/routes' })}
						enableLabel="Set up traffic"
						description="Route HTTP and TCP traffic to your backends."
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

function countLabel(count: number, singular: string, plural: string, hidden: boolean) {
	return hidden ? `${plural} hidden` : `${count} ${count === 1 ? singular : plural}`;
}

function SurfaceRow(props: {
	description: string;
	disabled: boolean;
	docs?: string;
	enabled: boolean;
	enableLabel?: string;
	icon: ReactNode;
	actions?: ReactNode;
	manageLabel: string;
	onEnable: () => void;
	overview: Array<string | undefined>;
	// On first run the goal cards carry the actions, so the row drops its primary button.
	quiet?: boolean;
	setupLabel: string;
	setupNeeded: boolean;
	setupText: string;
	setupHash?: string;
	setupSearch?: Record<string, string>;
	setupTo: string;
	title: string;
}) {
	const docsLink = props.docs ? (
		<Button
			type="link"
			icon={<BookOpen size={16} />}
			href={`https://agentgateway.dev/docs/standalone/latest/${props.docs}`}
			target="_blank"
			rel="noreferrer"
		>
			Docs
		</Button>
	) : null;

	if (!props.enabled) {
		return (
			<div className="surface-row">
				<div className="surface-row-main">
					<div className="surface-row-title">
						{props.icon}
						<strong>{props.title}</strong>
					</div>
					<p>{props.description}</p>
				</div>
				<div className="surface-row-actions">
					{docsLink}
					{props.quiet ? null : (
						<Button type="primary" disabled={props.disabled} onClick={props.onEnable}>
							{props.enableLabel ?? props.setupLabel}
						</Button>
					)}
				</div>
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
					<>
						{docsLink}
						{props.quiet ? null : (
							<ButtonLink
								color="primary"
								variant="solid"
								to={props.setupTo}
								hash={props.setupHash}
								search={props.setupSearch}
							>
								{props.setupLabel}
							</ButtonLink>
						)}
					</>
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
