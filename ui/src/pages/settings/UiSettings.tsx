import { Fragment, useEffect, useMemo, useState } from 'react';

import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { ConfirmDialog, Dropdown, Panel, StatusBanner } from '@/components/Primitives';
import { contentKeys } from '@/contentKeys';
import type { LocalUIConfig } from '@/gateway-config';
import {
	runtimeConfigError,
	useConfigResourcesByKind,
	useRawGatewayConfig,
	useRuntimeInfo,
	useUpdateConfig
} from '@/hooks';
import { tr } from '@/i18n';
import { PolicyCatalogPage } from '@/pages/Policies';
import type { PolicyKey } from '@/policies/types';
import { trafficGatewayMap } from '@/traffic';
import type { GatewayConfig, TrafficGateway } from '@/types';

const noneGateway = '__none__';

const uiPolicyKeys: PolicyKey[] = [
	'oidc',
	'jwtAuth',
	'authorization',
	'extAuthz',
	'basicAuth',
	'apiKey',
	'csrf',
	'cors'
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
			title={tr('nav.ui')}
			description={tr('tools.settings.ui.description')}
			schemaRoot="LocalUIPolicy"
			resourceKind="ui.policy"
			sections={[{ title: tr('tools.settings.ui.accessPoliciesSection'), keys: uiPolicyKeys }]}
			yamlDescription={tr('tools.settings.ui.yamlDescription')}
			policiesDisabled={!selectedGateway}
			policiesDisabledReason={tr('tools.settings.ui.policiesDisabledReason')}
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
	const gatewayOptions = gatewayReferenceOptions(props.gateways);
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
			<h3>{tr('nav.gateway')}</h3>
			<Panel className="settings-row">
				<div className="settings-row-label">
					<strong>{tr('tools.settings.ui.publicGateway')}</strong>
					<p>
						{props.gatewaysForbidden
							? tr('tools.settings.ui.gatewaysForbidden')
							: gatewayOptions.length
								? tr('tools.settings.ui.publicGatewayDescription')
								: tr('tools.settings.ui.addTrafficGatewayHint')}
					</p>
				</div>
				<div className="settings-row-control">
					<Dropdown
						ariaLabel={tr('tools.settings.ui.publicGatewayAriaLabel')}
						value={draftGateway}
						options={[{ value: noneGateway, label: tr('common.none') }, ...gatewayOptions]}
						disabled={update.isPending || !gatewayOptions.length || Boolean(props.configError)}
						onChange={setDraftGateway}
					/>
					{dirty ? (
						<div className="button-row">
							<ConfigDiffSaveActions
								config={props.config}
								diffTitle={tr('tools.settings.ui.diffTitle')}
								saveLabel={tr('tools.settings.ui.saveGateway')}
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
				<StatusBanner state="bad" title={tr('tools.settings.ui.configUnavailable')}>
					{props.configError.message}
				</StatusBanner>
			) : null}
			{update.isError ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{update.error.message}
				</StatusBanner>
			) : null}
			{confirming ? (
				<ConfirmDialog
					title={tr('tools.settings.ui.confirmChangeTitle')}
					destructive
					confirmLabel={tr('tools.settings.ui.saveGateway')}
					onCancel={() => setConfirming(false)}
					onConfirm={save}
				>
					<p>
						{renderStrongTokens(
							tr('tools.settings.ui.confirmRemovedFromGateway', {
								gateway: '[[gateway]]'
							}),
							{ gateway: selectedGateway ?? '' }
						)}
					</p>
					{draftGateway === noneGateway ? (
						<p>{tr('tools.settings.ui.confirmAdminOnly')}</p>
					) : (
						<p>
							{renderStrongTokens(
								tr('tools.settings.ui.confirmNewGateway', {
									gateway: '[[gateway]]'
								}),
								{ gateway: draftGateway }
							)}
						</p>
					)}
				</ConfirmDialog>
			) : null}
		</section>
	);
}

function renderStrongTokens(text: string, values: Record<string, string>) {
	const parts = text.split(/(\[\[[a-zA-Z0-9_]+\]\])/g).filter(Boolean);
	const keys = contentKeys(parts);
	return parts.map((part, index) => {
		const match = /^\[\[([a-zA-Z0-9_]+)\]\]$/.exec(part);
		if (match && Object.hasOwn(values, match[1])) {
			return <strong key={keys[index]}>{values[match[1]]}</strong>;
		}
		return <Fragment key={keys[index]}>{part}</Fragment>;
	});
}

function gatewayReferenceOptions(gateways: Record<string, TrafficGateway>) {
	return Object.entries(gateways).flatMap(([name, gateway]) => {
		const listeners = gateway.listeners ?? [];
		if (!listeners.length) {
			return [
				{
					value: name,
					label: name,
					description: gatewayDescription(gateway)
				}
			];
		}
		return [
			{
				value: name,
				label: tr('tools.settings.ui.gatewayAllListeners', { name }),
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
	return gateway.port ? tr('tools.settings.ui.gatewayPort', { port: gateway.port }) : undefined;
}

function firstGatewayRef(gateways: LocalUIConfig['gateways'] | undefined) {
	if (Array.isArray(gateways)) return gateways[0];
	return gateways;
}

function implicitDefaultUiGateway(config: GatewayConfig, gateway: string) {
	return Boolean(config.gateways?.default) && gateway === 'default';
}
