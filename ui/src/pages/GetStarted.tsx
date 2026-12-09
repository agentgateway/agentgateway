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
import { useLocale } from '@/i18n';
import { trafficGatewayMap } from '@/traffic';

type SurfaceKind = 'llm' | 'mcp' | 'traffic';

const surfaceConfig: Record<
	SurfaceKind,
	{
		title: string;
		description: string;
		enabled: (config: RuntimeInfo['config']) => boolean;
		destination: string;
		destinationLabel: string;
	}
> = {
	llm: {
		title: 'Enable LLM',
		description: 'Add LLM settings to the configuration, then set up models.',
		enabled: config => Boolean(config?.llm),
		destination: '/llm/models',
		destinationLabel: 'Continue to models'
	},
	mcp: {
		title: 'Enable MCP',
		description: 'Add MCP settings to the configuration, then connect servers.',
		enabled: config => Boolean(config?.mcp),
		destination: '/mcp/servers',
		destinationLabel: 'Continue to servers'
	},
	traffic: {
		title: 'Enable Traffic',
		description: 'Add traffic settings to the configuration, then set up gateways and routes.',
		enabled: config => Boolean(config?.traffic),
		destination: '/traffic/gateways',
		destinationLabel: 'Continue to gateways'
	}
};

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
	const { t } = useLocale();
	const runtime = useRuntimeInfo();
	// The gateway choice is offered for LLM and MCP only.
	const chooseGateway = props.surface === 'llm' || props.surface === 'mcp';
	const rawConfig = useRawGatewayConfig({ enabled: chooseGateway });
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway', { enabled: chooseGateway });
	const enableSurface = useEnableSurface();
	const navigate = useNavigate();
	const surface = surfaceConfig[props.surface];
	const loading = runtime.isLoading || rawConfig.isLoading || gatewayQuery.isLoading;
	const configError =
		runtime.error ?? rawConfig.error ?? gatewayQuery.error ?? runtimeConfigError(runtime.data);
	const enabled = surface.enabled(runtime.data?.config);
	const [gateway, setGateway] = useState('');
	const gateways = { gateways: trafficGatewayMap(gatewayQuery.data?.resources) };
	const options = gatewayOptions(gateways, t);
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
					title={t('Opening {value1}', { value1: surface.destinationLabel.toLowerCase() })}
				/>
			</div>
		);
	}

	return (
		<div className="page-stack">
			<PageHeader title={t(surface.title)} description={t(surface.description)} />

			{loading ? <StatusBanner state="loading" title={t('Loading gateway configuration')} /> : null}
			{configError ? (
				<StatusBanner state="bad" title={t('Configuration API unavailable')}>
					{configError.message}
				</StatusBanner>
			) : null}
			{enableSurface.isError ? (
				<StatusBanner state="bad" title={t('Save failed')}>
					{enableSurface.error?.message}
				</StatusBanner>
			) : null}

			<Panel className="surface-enable-panel">
				{!enabled && chooseGateway ? (
					<details className="schema-details">
						<summary>{t('Advanced')}</summary>
						<FieldGroup label={t('Gateway')}>
							<Dropdown
								ariaLabel={t('Gateway')}
								value={gateway}
								onChange={setGateway}
								options={[
									{
										value: '',
										label: t('Automatic ({value1})', {
											value1: Array.isArray(defaultGateways)
												? defaultGateways.join(', ')
												: defaultGateways
										}),
										description: options.length
											? t('Use the configured gateway.')
											: t('Create a default gateway.')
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
							{t(surface.destinationLabel)}
						</ButtonLink>
					) : (
						<Button
							type="primary"
							disabled={loading || Boolean(configError) || enableSurface.isPending}
							onClick={() => void enable()}
						>
							{t('Enable')}
						</Button>
					)}
					<ButtonLink to="/">{t('Back to home')}</ButtonLink>
				</div>
			</Panel>
		</div>
	);
}
