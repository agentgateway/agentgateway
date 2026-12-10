import { useNavigate } from '@tanstack/react-router';
import { Button } from 'antd';
import { useEffect, useState } from 'react';

import type { RuntimeInfo } from '@/api/runtimeApi';
import { gatewayOptions } from '@/components/GatewayBindingEditor';
import {
	ButtonLink,
	Dropdown,
	FieldGroup,
	PageHeader,
	Panel,
	StatusBanner
} from '@/components/Primitives';
import { startupGatewayRefs } from '@/config';
import {
	runtimeConfigError,
	useConfigResourcesByKind,
	useEnableSurface,
	useRawGatewayConfig,
	useRuntimeInfo
} from '@/hooks';
import { tr, translateBackendError } from '@/i18n';
import { trafficGatewayMap } from '@/traffic';

type SurfaceKind = 'llm' | 'mcp' | 'traffic';

function getSurfaceConfig(surface: SurfaceKind): {
	title: string;
	description: string;
	enabled: (config: RuntimeInfo['config']) => boolean;
	destination: string;
	destinationName: string;
	destinationLabel: string;
} {
	if (surface === 'llm') {
		return {
			title: tr('getStarted.llm.title'),
			description: tr('getStarted.llm.description'),
			enabled: config => Boolean(config?.llm),
			destination: '/llm/models',
			destinationName: tr('nav.models'),
			destinationLabel: tr('getStarted.llm.continue')
		};
	}
	if (surface === 'mcp') {
		return {
			title: tr('getStarted.mcp.title'),
			description: tr('getStarted.mcp.description'),
			enabled: config => Boolean(config?.mcp),
			destination: '/mcp/servers',
			destinationName: tr('nav.servers'),
			destinationLabel: tr('getStarted.mcp.continue')
		};
	}
	return {
		title: tr('getStarted.traffic.title'),
		description: tr('getStarted.traffic.description'),
		enabled: config => Boolean(config?.traffic),
		destination: '/traffic/gateways',
		destinationName: tr('nav.gateways'),
		destinationLabel: tr('getStarted.traffic.continue')
	};
}

export function LlmGetStartedPage() {
	return <GetStartedPage surface="llm" />;
}

export function McpGetStartedPage() {
	return <GetStartedPage surface="mcp" />;
}

export function TrafficGetStartedPage() {
	return <GetStartedPage surface="traffic" />;
}

function GetStartedPage(props: { surface: SurfaceKind }) {
	const runtime = useRuntimeInfo();
	// The gateway choice is offered for LLM and MCP only.
	const chooseGateway = props.surface === 'llm' || props.surface === 'mcp';
	const rawConfig = useRawGatewayConfig({ enabled: chooseGateway });
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway', { enabled: chooseGateway });
	const enableSurface = useEnableSurface();
	const navigate = useNavigate();
	const surface = getSurfaceConfig(props.surface);
	const loading = runtime.isLoading || rawConfig.isLoading || gatewayQuery.isLoading;
	const configError =
		runtime.error ?? rawConfig.error ?? gatewayQuery.error ?? runtimeConfigError(runtime.data);
	const enabled = surface.enabled(runtime.data?.config);
	const [gateway, setGateway] = useState('');
	const gateways = { gateways: trafficGatewayMap(gatewayQuery.data?.resources) };
	const options = gatewayOptions(gateways);
	const defaultGateways = startupGatewayRefs({ ...gateways, ui: rawConfig.data?.ui });

	useEffect(() => {
		if (!loading && !configError && enabled) {
			void navigate({ to: surface.destination, replace: true });
		}
	}, [configError, enabled, loading, navigate, surface.destination]);

	async function enable() {
		if (enabled) {
			void navigate({ to: surface.destination });
			return;
		}
		try {
			await enableSurface.mutateAsync({
				surface: props.surface,
				gateway: gateway || undefined
			});
			void navigate({ to: surface.destination });
		} catch {
			// The enable mutation exposes the save error.
		}
	}

	if (!loading && !configError && enabled) {
		return (
			<div className="page-stack">
				<StatusBanner
					state="loading"
					title={tr('getStarted.opening', { destination: surface.destinationName })}
				/>
			</div>
		);
	}

	return (
		<div className="page-stack">
			<PageHeader title={surface.title} description={surface.description} />

			{loading ? <StatusBanner state="loading" title={tr('home.loadingConfig')} /> : null}
			{configError ? (
				<StatusBanner state="bad" title={tr('home.configApiUnavailable')}>
					{translateBackendError(configError.message)}
				</StatusBanner>
			) : null}
			{enableSurface.isError ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{enableSurface.error?.message ? translateBackendError(enableSurface.error.message) : null}
				</StatusBanner>
			) : null}

			<Panel className="surface-enable-panel">
				{!enabled && chooseGateway ? (
					<details className="schema-details">
						<summary>{tr('getStarted.advanced')}</summary>
						<FieldGroup label={tr('nav.gateway')}>
							<Dropdown
								ariaLabel={tr('nav.gateway')}
								value={gateway}
								onChange={setGateway}
								options={[
									{
										value: '',
										label: tr('getStarted.automaticGateway', {
											gateways: Array.isArray(defaultGateways)
												? defaultGateways.join(', ')
												: defaultGateways
										}),
										description: options.length
											? tr('getStarted.useConfiguredGateway')
											: tr('getStarted.createDefaultGateway')
									},
									...options
								]}
							/>
						</FieldGroup>
					</details>
				) : null}

				<div className="button-row">
					{enabled ? (
						<ButtonLink color="primary" variant="solid" to={surface.destination}>
							{surface.destinationLabel}
						</ButtonLink>
					) : (
						<Button
							type="primary"
							disabled={loading || Boolean(configError) || enableSurface.isPending}
							onClick={() => void enable()}
						>
							{tr('getStarted.enable')}
						</Button>
					)}
					<ButtonLink to="/">{tr('getStarted.backToHome')}</ButtonLink>
				</div>
			</Panel>
		</div>
	);
}
