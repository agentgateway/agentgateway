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
	useCreateModels,
	useEnableSurface,
	useRawGatewayConfig,
	useRuntimeInfo
} from '@/hooks';
import { useStartupModels } from '@/pages/StartupModels';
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
	const createModels = useCreateModels();
	const startup = useStartupModels(props.surface === 'llm' ? runtime.data?.modelHints : undefined);
	const redirect =
		enabled && !createModels.isPending && !createModels.isError && !enableSurface.isPending;
	const [gateway, setGateway] = useState('');
	const gateways = { gateways: trafficGatewayMap(gatewayQuery.data?.resources) };
	const options = gatewayOptions(gateways);
	const defaultGateways = startupGatewayRefs({ ...gateways, ui: rawConfig.data?.ui });

	useEffect(() => {
		if (!loading && !configError && redirect) {
			void navigate({ to: surface.destination, replace: true });
		}
	}, [configError, redirect, loading, navigate, surface.destination]);

	async function enable() {
		try {
			if (!enabled)
				await enableSurface.mutateAsync({
					surface: props.surface,
					gateway: gateway || undefined
				});
			if (startup.models.length) await createModels.mutateAsync(startup.models);
			void navigate({ to: surface.destination });
		} catch {
			// The mutations expose save errors.
		}
	}

	if (!loading && !configError && redirect) {
		return (
			<div className="page-stack">
				<StatusBanner state="loading" title={`Opening ${surface.destinationLabel.toLowerCase()}`} />
			</div>
		);
	}

	return (
		<div className="page-stack">
			<PageHeader title={surface.title} description={surface.description} />

			{loading ? <StatusBanner state="loading" title="Loading gateway configuration" /> : null}
			{configError ? (
				<StatusBanner state="bad" title="Configuration API unavailable">
					{configError.message}
				</StatusBanner>
			) : null}
			{enableSurface.isError ? (
				<StatusBanner state="bad" title="Save failed">
					{enableSurface.error?.message}
				</StatusBanner>
			) : null}

			<Panel className="surface-enable-panel">
				{createModels.isError && (
					<StatusBanner state="bad" title="Could not add models">
						{createModels.error.message}
					</StatusBanner>
				)}
				{startup.picker}
				{!enabled && chooseGateway ? (
					<details className="schema-details">
						<summary>Advanced</summary>
						<FieldGroup label="Gateway">
							<Dropdown
								ariaLabel="Gateway"
								value={gateway}
								onChange={setGateway}
								options={[
									{
										value: '',
										label: `Automatic (${Array.isArray(defaultGateways) ? defaultGateways.join(', ') : defaultGateways})`,
										description: options.length
											? 'Use the configured gateway.'
											: 'Create a default gateway.'
									},
									...options
								]}
							/>
						</FieldGroup>
					</details>
				) : null}

				<div className="button-row">
					{redirect ? (
						<ButtonLink color="primary" variant="solid" to={surface.destination}>
							{surface.destinationLabel}
						</ButtonLink>
					) : (
						<Button
							type="primary"
							disabled={
								loading ||
								Boolean(configError) ||
								enableSurface.isPending ||
								startup.incomplete ||
								createModels.isPending
							}
							onClick={() => void enable()}
						>
							{enabled ? 'Continue' : 'Enable'}
						</Button>
					)}
					<ButtonLink to="/">Back to home</ButtonLink>
				</div>
			</Panel>
		</div>
	);
}
