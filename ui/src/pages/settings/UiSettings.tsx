import { useEffect, useMemo, useState } from 'react';

import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { ConfirmDialog, Dropdown, Panel, StatusBanner } from '@/components/Primitives';
import type { LocalUIConfig } from '@/gateway-config';
import {
	runtimeConfigError,
	useConfigResourcesByKind,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig
} from '@/hooks';
import { PolicyCatalogPage } from '@/pages/Policies';
import type { PolicyKey } from '@/policies/types';
import { trafficGatewayMap } from '@/traffic';
import type { GatewayConfig, TrafficGateway } from '@/types';

const noneGateway = '__none__';

const uiPolicySections: Array<{ title: string; keys: PolicyKey[] }> = [
	{
		title: 'UI access policies',
		keys: ['authorization', 'extAuthz', 'csrf', 'cors'] as PolicyKey[]
	}
];

export function UiSettingsPage() {
	const runtime = useRuntimeInfo();
	const rawConfig = useRawGatewayConfig();
	const gatewayQuery = useConfigResourcesByKind('traffic.gateway');
	const gateways = useMemo(
		() => trafficGatewayMap(gatewayQuery.data?.resources),
		[gatewayQuery.data]
	);
	// Only the file sets `ui.gateways`; a `ui` section and a `default` gateway may also come from the
	// database.
	const selectedGateway =
		firstGatewayRef(rawConfig.data?.ui?.gateways) ??
		(runtime.data?.config?.ui && gateways.default ? 'default' : undefined);
	return (
		<PolicyCatalogPage
			title="UI"
			description="Choose where to serve the UI and manage access to the UI and its API."
			schemaRoot="LocalUIPolicy"
			resourceKind="ui.policy"
			sections={uiPolicySections}
			policyKeys={uiPolicySections.flatMap(section => section.keys)}
			yamlDescription="Read-only view of UI policies, including database-backed resources in hybrid mode."
			policiesDisabled={!selectedGateway}
			policiesDisabledReason="UI policies require the UI to be exposed on a gateway."
			beforePolicies={
				<UiGatewayPanel
					config={rawConfig.data}
					gateways={gateways}
					gatewaysForbidden={gatewayQuery.forbidden}
					selectedGateway={selectedGateway}
					configError={runtimeConfigError(runtime.data)}
				/>
			}
			onSavePolicy={(next, key, value) => {
				next.ui ??= {};
				next.ui.policies ??= {};
				(next.ui.policies as Record<string, unknown>)[key] = value;
			}}
		/>
	);
}

function UiGatewayPanel(props: {
	config: GatewayConfig | undefined;
	gateways: Record<string, TrafficGateway>;
	gatewaysForbidden: boolean;
	selectedGateway: string | undefined;
	configError: Error | null;
}) {
	const { selectedGateway } = props;
	const update = useUpdateConfig();
	const gatewayOptions = useMemo(() => gatewayReferenceOptions(props.gateways), [props.gateways]);
	const [draftGateway, setDraftGateway] = useState(selectedGateway ?? noneGateway);
	const [confirming, setConfirming] = useState(false);

	useEffect(() => {
		setDraftGateway(selectedGateway ?? noneGateway);
	}, [selectedGateway]);

	function save() {
		setConfirming(false);
		update.mutate(next => {
			applyUiGateway(next);
		});
	}

	function applyUiGateway(next: GatewayConfig) {
		if (draftGateway === noneGateway) {
			delete next.ui;
			return;
		}
		next.ui ??= {};
		if (implicitDefaultUiGateway(next, draftGateway)) {
			delete next.ui.gateways;
		} else {
			next.ui.gateways = draftGateway;
		}
	}

	const dirty = draftGateway !== (selectedGateway ?? noneGateway);

	return (
		<section className="policy-page-section">
			<h3>Gateway</h3>
			<Panel className="settings-row">
				<div className="settings-row-label">
					<strong>Public gateway</strong>
					<p>
						{props.gatewaysForbidden
							? 'Gateways are hidden: you do not have access to list traffic gateways.'
							: gatewayOptions.length
								? 'Serve the UI on a traffic gateway in addition to the admin interface.'
								: 'Add a traffic gateway to serve the UI outside the admin interface.'}
					</p>
				</div>
				<div className="settings-row-control">
					<Dropdown
						ariaLabel="Public UI gateway"
						value={draftGateway}
						options={[{ value: noneGateway, label: 'None' }, ...gatewayOptions]}
						disabled={update.isPending || !gatewayOptions.length || Boolean(props.configError)}
						onChange={setDraftGateway}
					/>
					{dirty ? (
						<div className="button-row">
							<ConfigDiffSaveActions
								config={props.config}
								diffTitle="UI gateway config diff"
								saveLabel="Save UI gateway"
								saving={update.isPending}
								saveDisabled={!props.config}
								onSave={() => (selectedGateway ? setConfirming(true) : save())}
								applyDiff={applyUiGateway}
							/>
						</div>
					) : null}
				</div>
			</Panel>
			{props.configError ? (
				<StatusBanner state="bad" title="Configuration unavailable">
					{props.configError.message}
				</StatusBanner>
			) : null}
			{update.isError ? (
				<StatusBanner state="bad" title="Save failed">
					{update.error.message}
				</StatusBanner>
			) : null}
			{confirming ? (
				<ConfirmDialog
					title="Change UI gateway?"
					destructive
					confirmLabel="Save UI gateway"
					onCancel={() => setConfirming(false)}
					onConfirm={save}
				>
					<p>
						The UI will no longer be served on <strong>{selectedGateway}</strong>. If you are
						accessing the UI through that gateway, you will lose access to this page.
					</p>
					{draftGateway === noneGateway && props.config?.ui?.clientSetup && (
						<p>This also removes your saved client defaults.</p>
					)}
					{draftGateway === noneGateway ? (
						<p>
							The UI will only be reachable on the admin interface, which listens on localhost by
							default and may not be reachable when running in a container.
						</p>
					) : (
						<p>
							The UI will be served on <strong>{draftGateway}</strong> instead.
						</p>
					)}
				</ConfirmDialog>
			) : null}
		</section>
	);
}

function gatewayReferenceOptions(gateways: Record<string, TrafficGateway>) {
	return Object.entries(gateways).flatMap(([name, gateway]) => {
		const listeners = gateway.listeners ?? [];
		if (!listeners.length) {
			return [
				{
					value: name,
					label: name,
					description: gateway.port ? `Port ${gateway.port}` : undefined
				}
			];
		}
		return [
			{
				value: name,
				label: `${name} (all listeners)`,
				description: gatewayDescription(gateway)
			},
			...listeners.map((listener, index) => {
				const listenerName = listener.name ?? `listener${index}`;
				return {
					value: `${name}/${listenerName}`,
					label: `${name}/${listenerName}`,
					description: listener.hostname || gatewayDescription(gateway)
				};
			})
		];
	});
}

function gatewayDescription(gateway: TrafficGateway) {
	return gateway.port ? `Port ${gateway.port}` : undefined;
}

function firstGatewayRef(gateways: LocalUIConfig['gateways'] | undefined) {
	if (Array.isArray(gateways)) return gateways[0];
	return gateways;
}

function implicitDefaultUiGateway(config: GatewayConfig, gateway: string) {
	return Boolean(config.gateways?.default) && gateway === 'default';
}
