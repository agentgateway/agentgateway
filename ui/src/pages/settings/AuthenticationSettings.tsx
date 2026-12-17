import { useBlocker } from '@tanstack/react-router';
import { Button, Checkbox, Tag } from 'antd';
import { FileKey2, Fingerprint, KeyRound, ShieldUser, UserLock } from 'lucide-react';
import type { ComponentType } from 'react';
import { useEffect, useState } from 'react';

import type { ConfigResource } from '@/api/configResourcesApi';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import {
	ButtonLink,
	ConfirmDialog,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { blocksAnonymous } from '@/credentialDisplay';
import type { AuthCredential } from '@/gateway-config';
import {
	useConfigResourcesByKind,
	useDeleteConfigResource,
	useLoadedRow,
	useUpsertConfigResource,
	useUpsertPolicyResource
} from '@/hooks';
import { IdentifyOnlyContext } from '@/policies/IdentifyOnly';
import { PolicyDrawer } from '@/policies/PolicyDrawer';
import { policyUi } from '@/policies/registry';
import type { PolicyKey } from '@/policies/types';
import { useSchemaHelp } from '@/schemaHelp';
import type { TrafficGateway } from '@/types';
import {
	type Feature,
	type FeatureKey,
	featureAccess,
	useAuthentication
} from '@/useAuthentication';

type SignInKey = 'oidc' | 'apiKey' | 'mcpAuthentication' | 'jwtAuth' | 'basicAuth';
type Policies = Record<string, unknown>;

// Sign-in methods on a gateway only identify callers. Each feature then chooses which of them it
// requires, so the methods are saved in a mode that never rejects requests on its own.
const signInMethods: Array<{
	key: SignInKey;
	credential: AuthCredential;
	title: string;
	description: string;
	icon: ComponentType<{ size?: number }>;
	identifyOnly: Policies;
}> = [
	{
		key: 'oidc',
		credential: 'oidc',
		title: 'SSO',
		description: 'People sign in through your identity provider (Okta, Google, Entra, ...).',
		icon: Fingerprint,
		identifyOnly: { credentials: 'passive' }
	},
	{
		key: 'apiKey',
		credential: 'apiKey',
		title: 'API keys',
		description: 'Accept global API keys on this gateway.',
		icon: KeyRound,
		identifyOnly: { mode: 'permissive' }
	},
	{
		key: 'mcpAuthentication',
		credential: 'jwtAuth',
		title: 'MCP client sign-in',
		description:
			'MCP apps such as Claude Desktop, Cursor or VS Code open your identity provider (Okta, Entra, ...) in a browser, then send the token they get with each tool call.',
		icon: ShieldUser,
		identifyOnly: { mode: 'permissive' }
	},
	{
		key: 'jwtAuth',
		credential: 'jwtAuth',
		title: 'JWT',
		description: 'Apps send JWTs signed by a key you trust.',
		icon: FileKey2,
		identifyOnly: { mode: 'permissive' }
	},
	{
		key: 'basicAuth',
		credential: 'basicAuth',
		title: 'Basic auth',
		description: 'Usernames and passwords from an htpasswd file.',
		icon: UserLock,
		identifyOnly: { mode: 'optional' }
	}
];

const credentials: Array<{ value: AuthCredential; label: string; setupName: string }> = [
	{ value: 'oidc', label: 'SSO', setupName: 'SSO' },
	{ value: 'apiKey', label: 'API key', setupName: 'API keys' },
	{ value: 'jwtAuth', label: 'JWT', setupName: 'MCP client sign-in or JWT' },
	{ value: 'basicAuth', label: 'Basic auth', setupName: 'Basic auth' }
];

const featureInfo: Record<FeatureKey, { label: string; description: string }> = {
	ui: { label: 'UI', description: 'This web console.' },
	llm: { label: 'LLM', description: 'Model requests from apps and agents.' },
	mcp: { label: 'MCP', description: 'Tool calls from MCP clients.' }
};

type ConfirmState =
	| { kind: 'ui'; requires: boolean }
	| { kind: 'uiNoSso' }
	| { kind: 'sso'; gateway: string; next: TrafficGateway }
	| { kind: 'blocked'; method: string; features: string[] }
	| { kind: 'switch'; gateway: string; key: SignInKey }
	| { kind: 'mcpOnly'; only: boolean };

export function AuthenticationSettingsPage() {
	const {
		runtime,
		targets,
		features,
		loading,
		unavailable,
		uiPolicies,
		gatewayRows,
		mcpPolicies,
		config
	} = useAuthentication();
	const [editingUi, setEditingUi] = useState<SignInKey>();
	const uiRow = useLoadedRow(uiPolicies, 'ui.policy', editingUi);
	const help = useSchemaHelp();
	const globalKeys = useConfigResourcesByKind('identity.apiKey');
	const upsertGateway = useUpsertConfigResource();
	const upsertPolicy = useUpsertPolicyResource();
	const deleteResource = useDeleteConfigResource();
	const [editing, setEditing] = useState<{
		gateway: string;
		key: SignInKey;
		row?: ConfigResource;
	} | null>(null);
	const mcpRow = mcpPolicies.find(row => row.id === 'mcpAuthentication');
	const [draft, setDraft] = useState<
		Partial<Record<FeatureKey, { values: AuthCredential[]; row?: ConfigResource }>>
	>({});
	const [confirm, setConfirm] = useState<ConfirmState | null>(null);
	const [applying, setApplying] = useState(false);
	const [focused] = useState(() => decodeURIComponent(window.location.hash.slice(1)));
	useEffect(() => {
		if (!loading && focused) document.getElementById(focused)?.scrollIntoView({ block: 'center' });
	}, [loading, focused]);

	function methodSummary(key: SignInKey, value: unknown) {
		const policy = value as { issuer?: string; keys?: unknown[] };
		if (key === 'apiKey') {
			const total = globalKeys.data?.resources.length;
			const local = policy.keys?.length ?? 0;
			const global =
				total === undefined ? 'Global keys' : `${total} global ${total === 1 ? 'key' : 'keys'}`;
			return local ? `${global} + ${local} local` : global;
		}
		return policy.issuer?.replace(/^https?:\/\//, '') ?? 'Set up';
	}
	const accepts = (feature: Feature) => draft[feature.key]?.values ?? feature.saved;
	const changed = features.filter(feature => !sameSet(accepts(feature), feature.saved));
	const dirty = changed.length > 0 && !applying;
	const blocker = useBlocker({
		shouldBlockFn: ({ current, next }) => dirty && current.pathname !== next.pathname,
		enableBeforeUnload: dirty,
		withResolver: true
	});
	const fileOwned =
		runtime.data?.ui.configStoreMode === 'file' ||
		uiPolicies?.some(row => row.id === 'requireAuthentication' && row.source === 'file') === true;
	const saving =
		applying || upsertGateway.isPending || upsertPolicy.isPending || deleteResource.isPending;
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	function readOnlyReason(row: ConfigResource | undefined, allowUnsaved = false) {
		if (saving) return 'Saving…';
		if (hybrid && row?.source === 'file') return 'Set in the config file. Change it there.';
		if (!allowUnsaved && changed.length) return 'Save or discard your changes first.';
	}
	const saveError =
		upsertGateway.error?.message ?? upsertPolicy.error?.message ?? deleteResource.error?.message;
	const usedGateways = [...new Set(features.flatMap(feature => feature.listenerRefs))];
	const shownGateways = usedGateways.length ? usedGateways : Object.keys(targets);
	const uiFeature = features.find(feature => feature.key === 'ui');
	function toggle(feature: Feature, credential: AuthCredential, checked: boolean) {
		let next = accepts(feature).filter(value => value !== credential);
		if (checked) next = [...next, credential];
		setDraft(current => ({
			...current,
			[feature.key]: sameSet(next, feature.saved)
				? undefined
				: {
						values: ordered(next),
						row: current[feature.key]?.row ?? feature.requirement
					}
		}));
	}

	function requestSave() {
		const ui = changed.find(feature => feature.key === 'ui');
		const next = ui ? accepts(ui) : [];
		if (ui && next.length && !next.includes('oidc')) {
			setConfirm({ kind: 'uiNoSso' });
		} else if (ui && !ui.saved.length) {
			setConfirm({ kind: 'ui', requires: true });
		} else if (ui && !next.length) {
			setConfirm({ kind: 'ui', requires: false });
		} else {
			void applyDraft();
		}
	}

	async function applyDraft() {
		setConfirm(null);
		setApplying(true);
		try {
			for (const feature of changed) {
				const next = accepts(feature);
				const row = draft[feature.key]?.row;
				if (next.length) {
					await upsertPolicy.mutateAsync({
						kind: feature.kind,
						id: 'requireAuthentication',
						value: next,
						row
					});
				} else if (feature.policies.requireAuthentication !== undefined) {
					await deleteResource.mutateAsync({
						kind: feature.kind,
						id: 'requireAuthentication',
						row
					});
				}
			}
			setDraft({});
		} catch {
			// The error is shown from the mutation state.
		} finally {
			setApplying(false);
		}
	}

	function gatewayPayload(ref: string, updated: TrafficGateway) {
		const { name, gateway, index } = targets[ref];
		const next =
			index < 0
				? updated
				: {
						...gateway,
						listeners: gateway.listeners?.map((listener, i) => (i === index ? updated : listener))
					};
		return {
			kind: 'traffic.gateway' as const,
			value: {
				name,
				...Object.fromEntries(Object.entries(next).filter(([, value]) => value != null))
			},
			previousId: name,
			row: editing?.row ?? gatewayRows?.find(row => row.id === name)
		};
	}

	function saveGateway(name: string, gateway: TrafficGateway) {
		upsertGateway.mutate(gatewayPayload(name, gateway), { onSuccess: () => setEditing(null) });
	}

	// Features that would lose their only way to sign in if this method were turned off.
	function dependents(gatewayName: string, key: SignInKey) {
		const gateway = targets[gatewayName].listener as Policies;
		const method = signInMethods.find(item => item.key === key);
		if (!method) return [];
		return features.filter(
			feature =>
				feature.listenerRefs.includes(gatewayName) &&
				((feature.saved.includes(method.credential) &&
					!providers(method.credential).some(
						other => other !== key && (gateway[other] || feature.policies[other])
					)) ||
					featureLocks(feature).includes(method))
		);
	}

	const mcpFeature = features.find(feature => feature.key === 'mcp');
	const mcpOnlyReason = readOnlyReason(mcpRow) ?? readOnlyReason(mcpFeature?.requirement);
	const warnings = [];
	for (const { id, value } of mcpPolicies)
		if (id.endsWith(':requireAuthentication') && Array.isArray(value) && !value.length)
			warnings.push(` ${id.slice(0, id.lastIndexOf(':'))} may become public.`);
	// MCP client sign-in belongs to MCP itself, so it is saved in `mcp.policy` instead of on a gateway.
	function methodValue(gatewayName: string, key: SignInKey) {
		if (key === 'mcpAuthentication') return mcpFeature?.policies.mcpAuthentication;
		return (targets[gatewayName].listener as Policies | undefined)?.[key];
	}

	function saveMcpAuthentication(value: unknown) {
		const done = { onSuccess: () => setEditing(null) };
		if (value === undefined) {
			deleteResource.mutate(
				{ kind: 'mcp.policy', id: 'mcpAuthentication', row: editing?.row },
				done
			);
		} else {
			upsertPolicy.mutate(
				{ kind: 'mcp.policy', id: 'mcpAuthentication', value, row: editing?.row },
				done
			);
		}
	}

	// Methods a feature sets up itself (LLM virtual keys, MCP client sign-in, or older UI sign-in)
	// that turn away anyone without them, so the feature cannot accept anything else.
	function featureLocks(feature: Feature) {
		return signInMethods.filter(method =>
			blocksAnonymous(method.key, feature.policies[method.key])
		);
	}

	function unavailableReason(feature: Feature, credential: AuthCredential) {
		if (!feature.listenerRefs.length) return 'This feature has no gateway.';
		if (feature.key === 'ui' && credential === 'oidc') {
			if (config?.ui?.basePath != null) return 'UI sign-in requires removing ui.basePath.';
			for (const name of feature.listenerRefs) {
				const oidc = targets[name].listener.oidc;
				if (!oidc) return `Set up SSO on gateway ${name} first.`;
				if (oidc.login != null || oidc.logout != null)
					return `Remove custom login and logout settings on gateway ${name}. The UI manages both paths.`;
			}
		}
		const locks = featureLocks(feature);
		const label = featureInfo[feature.key].label;
		if (locks.some(method => method.credential === credential)) {
			return `${label} requires this on every request by its own setting.`;
		}
		if (locks.length) {
			return `${label} only lets in ${locks.map(method => method.title).join(' and ')}, so it cannot accept other methods.`;
		}
		const available =
			feature.listeners.length &&
			feature.listeners.every(listener =>
				providers(credential).some(key => (listener as Policies)[key] || feature.policies[key])
			);
		const setupName = credentials.find(item => item.value === credential)?.setupName;
		if (!available) return `Set up ${setupName} on every gateway serving ${label}.`;
		return undefined;
	}

	async function applyMcpOnly(only: boolean) {
		const mcp = mcpFeature as Feature;
		const value = {
			...(mcp.policies.mcpAuthentication as Policies),
			mode: only ? 'strict' : 'permissive'
		};
		setConfirm(null);
		setApplying(true);
		try {
			if (only) {
				await upsertPolicy.mutateAsync({ kind: 'mcp.policy', id: 'mcpAuthentication', value });
				if (mcp.policies.requireAuthentication !== undefined) {
					await deleteResource.mutateAsync({ kind: 'mcp.policy', id: 'requireAuthentication' });
				}
			} else {
				await upsertPolicy.mutateAsync({
					kind: 'mcp.policy',
					id: 'requireAuthentication',
					value: ordered([...mcp.saved, 'jwtAuth'])
				});
				await upsertPolicy.mutateAsync({ kind: 'mcp.policy', id: 'mcpAuthentication', value });
			}
		} catch {
			// The error is shown from the mutation state.
		} finally {
			setApplying(false);
		}
	}

	function switchPlan(gatewayName: string, key: SignInKey) {
		const method = signInMethods.find(item => item.key === key) as SignInMethod;
		const blocking = blocksAnonymous(key, methodValue(gatewayName, key));
		const affected = features.filter(
			feature =>
				feature.listenerRefs.includes(gatewayName) &&
				(key !== 'mcpAuthentication' || feature.key === 'mcp') &&
				feature.saved.length === 0
		);
		return { method, blocking, protect: blocking ? affected : [] };
	}

	async function applySwitch(gatewayName: string, key: SignInKey) {
		const { method, protect } = switchPlan(gatewayName, key);
		setConfirm(null);
		setApplying(true);
		try {
			for (const feature of protect) {
				await upsertPolicy.mutateAsync({
					kind: feature.kind,
					id: 'requireAuthentication',
					value: [method.credential]
				});
			}
			const value = { ...(methodValue(gatewayName, key) as Policies), ...method.identifyOnly };
			if (key === 'mcpAuthentication') {
				await upsertPolicy.mutateAsync({ kind: 'mcp.policy', id: key, value });
			} else {
				await upsertGateway.mutateAsync(
					gatewayPayload(gatewayName, { ...targets[gatewayName].listener, [key]: value })
				);
			}
		} catch {
			// The error is shown from the mutation state.
		} finally {
			setApplying(false);
		}
	}

	if (loading || unavailable)
		return (
			<div className="page-stack">
				<PageHeader title="Authentication" />
				{loading ? (
					<StatusBanner state="loading" title="Loading authentication settings" />
				) : (
					<StatusBanner state="bad" title="Could not load authentication settings">
						Reload the page to try again. Editing is disabled until all policies are available.
					</StatusBanner>
				)}
			</div>
		);
	const editingMethod = signInMethods.find(method => method.key === editing?.key);
	const editingGateway = editing ? targets[editing.gateway]?.listener : undefined;
	const editingPolicies =
		editing?.key === 'mcpAuthentication' ? mcpFeature?.policies : (editingGateway as Policies);

	return (
		<div className="page-stack">
			<PageHeader title="Authentication" />
			{blocker.status === 'blocked' && (
				<ConfirmDialog
					title="Discard unsaved changes?"
					destructive
					confirmLabel="Discard changes"
					onCancel={blocker.reset}
					onConfirm={blocker.proceed}
				>
					<p>Your authentication changes will be lost.</p>
				</ConfirmDialog>
			)}

			{saveError && !editing && !editingUi ? (
				<StatusBanner state="bad" title="Save failed">
					{saveError}
				</StatusBanner>
			) : null}

			{shownGateways.length === 0 ? (
				<Panel>
					<p className="muted-copy">Add a traffic gateway before setting up sign-in.</p>
				</Panel>
			) : null}
			{shownGateways.map(name => {
				const served = features.filter(feature => feature.listenerRefs.includes(name));
				return (
					<section className="policy-page-section" key={name}>
						<h3>
							{shownGateways.length > 1 || name.includes('/')
								? `Sign-in methods on ${name}`
								: 'Sign-in methods'}
						</h3>
						<div className="auth-methods">
							{signInMethods.map(method => {
								const mcpOnly = method.key === 'mcpAuthentication';
								if (mcpOnly && !served.includes(mcpFeature as Feature)) return null;
								const value = methodValue(name, method.key);
								const on = Boolean(value);
								const enforcing = !mcpOnly && enforces(method, value);
								const blocking = blocksAnonymous(method.key, value);
								const mcpLocked = mcpOnly && blocking;
								const row = mcpOnly
									? mcpRow
									: gatewayRows?.find(row => row.id === targets[name].name);
								const editReason = readOnlyReason(row);
								const switchReason =
									editReason ??
									(enforcing
										? switchPlan(name, method.key)
												.protect.map(
													feature =>
														readOnlyReason(feature.requirement) ??
														unavailableReason(feature, method.credential)
												)
												.find(Boolean)
										: undefined);
								const ownConfigs = served.filter(
									feature =>
										!mcpOnly &&
										Boolean(feature.policies[method.key]) &&
										(feature.key === 'ui' ||
											blocksAnonymous(method.key, feature.policies[method.key]))
								);
								const usable = served.filter(
									feature =>
										(on || Boolean(feature.policies[method.key])) &&
										(!mcpOnly || feature.key === 'mcp')
								);
								const Icon = method.icon;
								return (
									<Panel
										id={name === shownGateways[0] ? method.key : undefined}
										className={[
											'auth-method',
											on && 'on',
											focused === method.key && name === shownGateways[0] && 'focused'
										]
											.filter(Boolean)
											.join(' ')}
										key={method.key}
									>
										<div className="auth-method-header">
											<span className="policy-icon">
												<Icon size={18} />
											</span>
											<span className="auth-method-title">
												<strong>
													{method.title}
													{on ? <Tag color="success">On</Tag> : null}
													{enforcing ? (
														<Tag color="warning">
															{blocking ? 'Required on every request' : 'Rejects other tokens'}
														</Tag>
													) : null}
												</strong>
												<small>{on ? methodSummary(method.key, value) : method.description}</small>
											</span>
											<Tooltip content={editReason}>
												<Button
													type={on ? 'default' : 'primary'}
													ghost={!on}
													disabled={Boolean(editReason)}
													onClick={() => setEditing({ gateway: name, key: method.key, row })}
												>
													{on ? 'Edit' : 'Set up'}
												</Button>
											</Tooltip>
										</div>
										{enforcing ? (
											<div className="auth-method-enforcing">
												<p>
													{blocking
														? `This blocks every request on this gateway without ${method.title} by itself.`
														: `This rejects requests whose token it does not recognize, so other sign-in methods can fail on this gateway.`}{' '}
													Switch it to per-feature to choose what accepts it.
												</p>
												<Tooltip content={switchReason}>
													<Button
														disabled={Boolean(switchReason)}
														onClick={() =>
															setConfirm({ kind: 'switch', gateway: name, key: method.key })
														}
													>
														Switch to per-feature
													</Button>
												</Tooltip>
											</div>
										) : usable.length ? (
											<div className="auth-method-uses">
												<span className="auth-method-uses-label">Accepted by</span>
												{usable.map(feature => {
													const current = accepts(feature);
													const locked = featureLocks(feature).some(
														item => item.credential === method.credential
													);
													const checked = locked || current.includes(method.credential);
													const reason =
														readOnlyReason(feature.requirement, true) ??
														(locked || !checked
															? unavailableReason(feature, method.credential)
															: undefined);
													const box = (
														<Checkbox
															key={feature.key}
															checked={checked}
															disabled={locked || Boolean(reason)}
															onChange={event =>
																toggle(feature, method.credential, event.target.checked)
															}
														>
															{featureInfo[feature.key].label}
														</Checkbox>
													);
													return reason ? (
														<Tooltip key={feature.key} focusable content={reason}>
															{box}
														</Tooltip>
													) : (
														<span key={feature.key}>{box}</span>
													);
												})}
												{mcpOnly && on ? (
													<Tooltip content={mcpOnlyReason}>
														<Checkbox
															checked={mcpLocked}
															disabled={Boolean(mcpOnlyReason)}
															onChange={event =>
																setConfirm({ kind: 'mcpOnly', only: event.target.checked })
															}
														>
															Only allow this for MCP
														</Checkbox>
													</Tooltip>
												) : null}
											</div>
										) : on ? (
											<p className="auth-method-note muted-copy">
												Nothing on this gateway can use it yet.
											</p>
										) : null}
										{ownConfigs.map(feature => {
											const label = featureInfo[feature.key].label;
											const uiReason = readOnlyReason(
												uiPolicies?.find(row => row.id === method.key)
											);
											return (
												<div className="auth-method-own" key={feature.key}>
													<p>
														{blocksAnonymous(method.key, feature.policies[method.key])
															? `${label} requires ${method.title} on every request.`
															: `${label} has its own ${method.title} settings.`}
													</p>
													{feature.key === 'ui' ? (
														<Tooltip content={uiReason}>
															<Button
																disabled={Boolean(uiReason)}
																onClick={() => setEditingUi(method.key)}
															>
																Edit UI sign-in
															</Button>
														</Tooltip>
													) : feature.key === 'llm' ? (
														<ButtonLink to="/llm/policies">LLM policies</ButtonLink>
													) : (
														<ButtonLink to="/mcp/policies">MCP policies</ButtonLink>
													)}
												</div>
											);
										})}
									</Panel>
								);
							})}
						</div>
					</section>
				);
			})}

			{features.length ? (
				<section className="policy-page-section">
					<h3>Access summary</h3>
					<Panel className="auth-summary">
						{features.map(feature => {
							const name = (value: AuthCredential) => {
								const titles = signInMethods
									.filter(
										method =>
											method.credential === value &&
											(feature.listeners.some(listener => (listener as Policies)[method.key]) ||
												feature.policies[method.key])
									)
									.map(method => method.title);
								return titles.length
									? titles.join(' or ')
									: credentials.find(item => item.value === value)?.label;
							};
							const { all, any, mixed, authorization } = featureAccess(feature, accepts(feature));
							const needs = [all.map(name).join(' and '), any.map(name).join(' or ')]
								.filter(Boolean)
								.join(', and ');
							return (
								<div className="auth-summary-item" key={feature.key}>
									<span>
										<strong>{featureInfo[feature.key].label}</strong>
										<small>{featureInfo[feature.key].description}</small>
									</span>
									{mixed ? (
										<Tag>Varies by listener</Tag>
									) : needs ? (
										<Tag color="success">Needs {needs}</Tag>
									) : authorization ? (
										<Tag>Authorization rules apply</Tag>
									) : (
										<Tag color="warning">No sign-in required</Tag>
									)}
								</div>
							);
						})}
					</Panel>
				</section>
			) : null}

			{changed.length ? (
				<div className="button-row auth-save-actions">
					<span>Unsaved changes</span>
					<ConfigDiffSaveActions
						diffTitle="Authentication changes"
						saveLabel="Save"
						saveDisabled={changed.some(feature =>
							Boolean(readOnlyReason(feature.requirement, true))
						)}
						saving={saving}
						resourceDiff={() => ({
							original: Object.fromEntries(
								changed.map(feature => [feature.key, requirePolicy(feature.saved)])
							),
							modified: Object.fromEntries(
								changed.map(feature => [feature.key, requirePolicy(accepts(feature))])
							)
						})}
						onCancel={() => setDraft({})}
						onSave={requestSave}
					/>
				</div>
			) : null}

			{editingUi && uiRow && uiFeature ? (
				<PolicyDrawer
					policyKey={editingUi}
					title={`UI sign-in · ${policyUi[editingUi]?.title}`}
					customEditor={policyUi[editingUi]?.customEditor}
					policyValue={uiRow.value}
					policies={uiFeature.policies}
					help={help}
					schemaRoot="LocalUIPolicy"
					saving={saving}
					saveError={saveError}
					config={config}
					databaseBacked={
						runtime.data?.ui.configStoreMode === 'hybrid' && uiRow.source === 'database'
					}
					onClose={() => setEditingUi(undefined)}
					applySaveDiff={(next, value) => {
						next.ui ??= {};
						next.ui.policies ??= {};
						(next.ui.policies as Policies)[editingUi] = value;
					}}
					onSave={value =>
						upsertPolicy.mutate(
							{ kind: 'ui.policy', id: editingUi, value, row: uiRow },
							{ onSuccess: () => setEditingUi(undefined) }
						)
					}
					onDisable={() =>
						deleteResource.mutate(
							{ kind: 'ui.policy', id: editingUi, row: uiRow },
							{ onSuccess: () => setEditingUi(undefined) }
						)
					}
				/>
			) : null}

			{editing && editingMethod && editingGateway && editingPolicies ? (
				<IdentifyOnlyContext.Provider value={true}>
					<PolicyDrawer
						key={`${editing.gateway}:${editing.key}`}
						policyKey={editing.key}
						title={
							editing.key === 'mcpAuthentication'
								? editingMethod.title
								: `${editingMethod.title} on ${editing.gateway}`
						}
						customEditor={policyUi[editing.key as PolicyKey]?.customEditor}
						policyValue={editingPolicies[editing.key] ?? null}
						policies={editingPolicies}
						help={help}
						schemaRoot={
							editing.key === 'mcpAuthentication' ? 'FilterOrPolicy' : 'LocalGatewayPolicy'
						}
						saving={saving}
						saveError={saveError}
						databaseBacked={
							runtime.data?.ui.configStoreMode !== 'hybrid' || editing.row?.source !== 'file'
						}
						onClose={() => setEditing(null)}
						onSave={value => {
							const saved = withMode(
								editingMethod,
								editingPolicies[editing.key],
								value as Policies
							);
							if (editing.key === 'mcpAuthentication') {
								saveMcpAuthentication(saved);
								return;
							}
							const next = { ...editingGateway, [editing.key]: saved };
							if (
								editing.key === 'oidc' &&
								uiFeature?.saved.includes('oidc') &&
								uiFeature.listenerRefs.includes(editing.gateway)
							) {
								setConfirm({ kind: 'sso', gateway: editing.gateway, next });
							} else {
								saveGateway(editing.gateway, next);
							}
						}}
						onDisable={() => {
							const blocked = dependents(editing.gateway, editing.key);
							if (blocked.length) {
								setConfirm({
									kind: 'blocked',
									method: editingMethod.title,
									features: blocked.map(feature => featureInfo[feature.key].label)
								});
								return;
							}
							if (editing.key === 'mcpAuthentication') {
								saveMcpAuthentication(undefined);
								return;
							}
							saveGateway(editing.gateway, { ...editingGateway, [editing.key]: undefined });
						}}
					/>
				</IdentifyOnlyContext.Provider>
			) : null}

			{confirm?.kind === 'uiNoSso' ? (
				<ConfirmDialog
					title="The UI will stop working in your browser"
					destructive
					confirmLabel="I understand, save anyway"
					onCancel={() => setConfirm(null)}
					onConfirm={() => void applyDraft()}
				>
					<p>
						<strong>
							The UI will require{' '}
							{accepts(uiFeature as Feature)
								.map(value => credentials.find(item => item.value === value)?.label)
								.join(' or ')}{' '}
							but not SSO.
						</strong>{' '}
						Browsers can only sign in through SSO, so opening the UI in a browser, including this
						page, will fail with "Unauthorized". Only tools that send these credentials themselves
						can use it.
					</p>
					<p>To keep the UI usable, cancel and tick UI under SSO too.</p>
					<UiRecovery fileOwned={fileOwned} />
				</ConfirmDialog>
			) : null}
			{confirm?.kind === 'ui' ? (
				<ConfirmDialog
					title={confirm.requires ? 'Require sign-in for the UI?' : 'Open the UI to anyone?'}
					confirmLabel="Save"
					destructive={!confirm.requires}
					onCancel={() => setConfirm(null)}
					onConfirm={() => void applyDraft()}
				>
					{confirm.requires ? (
						<>
							<p>
								After saving, everyone, including you, has to sign in with SSO to use the UI.
								{runtime.data?.user
									? null
									: ' You are not signed in yet, so you will be sent to the sign-in page.'}
							</p>
							<UiRecovery fileOwned={fileOwned} />
						</>
					) : (
						<p>Anyone who can reach the gateway will be able to use the UI without signing in.</p>
					)}
				</ConfirmDialog>
			) : null}
			{confirm?.kind === 'sso' ? (
				<ConfirmDialog
					title="Change SSO for the UI?"
					confirmLabel="Save SSO"
					onCancel={() => setConfirm(null)}
					onConfirm={() => {
						setConfirm(null);
						saveGateway(confirm.gateway, confirm.next);
					}}
				>
					<p>
						The UI requires this SSO. If the new settings are wrong, nobody can sign in to the UI.
					</p>
					<UiRecovery fileOwned={fileOwned} />
				</ConfirmDialog>
			) : null}
			{confirm?.kind === 'switch'
				? (() => {
						const plan = switchPlan(confirm.gateway, confirm.key);
						const label = (list: Feature[]) =>
							list.map(feature => featureInfo[feature.key].label).join(' and ');
						return (
							<ConfirmDialog
								title={`Switch ${plan.method.title} to per-feature?`}
								confirmLabel="Switch"
								onCancel={() => setConfirm(null)}
								onConfirm={() => void applySwitch(confirm.gateway, confirm.key)}
							>
								<p>
									{plan.blocking
										? `${plan.method.title} will no longer be required across this gateway.`
										: `The gateway will ignore invalid credentials for ${plan.method.title}. No new sign-in requirements will be added.`}
								</p>
								{plan.protect.length ? (
									<p>
										{label(plan.protect)} will require {plan.method.title} by default.
									</p>
								) : null}
								{!plan.blocking || confirm.key === 'mcpAuthentication' ? null : (
									<p>
										Other routes on this gateway will no longer require {plan.method.title} unless
										they set their own "Require authentication" policy.
										{mcpFeature?.listenerRefs.includes(confirm.gateway) && warnings}
									</p>
								)}
							</ConfirmDialog>
						);
					})()
				: null}
			{confirm?.kind === 'mcpOnly' ? (
				<ConfirmDialog
					title={
						confirm.only
							? 'Only allow MCP client sign-in for MCP?'
							: 'Let MCP accept other methods too?'
					}
					confirmLabel={confirm.only ? 'Only allow MCP client sign-in' : 'Allow other methods'}
					onCancel={() => setConfirm(null)}
					onConfirm={() => void applyMcpOnly(confirm.only)}
				>
					{confirm.only ? (
						<p>
							Every MCP request will need a token from MCP client sign-in. API keys, SSO and other
							methods will stop working for MCP.
						</p>
					) : (
						<p>
							MCP will require client sign-in by default. You can then allow other sign-in methods
							for MCP.{warnings}
						</p>
					)}
				</ConfirmDialog>
			) : null}
			{confirm?.kind === 'blocked' ? (
				<ConfirmDialog
					title={`${confirm.method} is in use`}
					confirmLabel="OK"
					cancelLabel={null}
					onCancel={() => setConfirm(null)}
					onConfirm={() => setConfirm(null)}
				>
					<p>
						{confirm.features.join(' and ')} {confirm.features.length > 1 ? 'require' : 'requires'}{' '}
						{confirm.method}. Untick it under "Accepted by" and save first, then turn it off.
					</p>
				</ConfirmDialog>
			) : null}
		</div>
	);
}

type SignInMethod = (typeof signInMethods)[number];

function enforces(method: SignInMethod, value: unknown) {
	if (!value || typeof value !== 'object') return false;
	return Object.entries(method.identifyOnly).some(
		([key, mode]) => (value as Policies)[key] !== mode
	);
}

// A method that already enforces keeps its saved mode, so editing it never opens anything up.
function withMode(method: SignInMethod, previous: unknown, value: Policies) {
	if (!enforces(method, previous)) return { ...value, ...method.identifyOnly };
	const next = { ...value };
	for (const key of Object.keys(method.identifyOnly)) {
		if (key in (previous as Policies)) next[key] = (previous as Policies)[key];
		else delete next[key];
	}
	return next;
}

function providers(credential: AuthCredential): SignInKey[] {
	return signInMethods.filter(method => method.credential === credential).map(method => method.key);
}

const uiRecoveryCommand =
	'curl -X DELETE http://localhost:15000/api/config/resources/ui.policy/requireAuthentication';

function UiRecovery({ fileOwned }: { fileOwned: boolean }) {
	if (fileOwned)
		return (
			<p>
				If you cannot sign in, remove <code>ui.policies.requireAuthentication</code> from the
				configuration file.
			</p>
		);
	return (
		<>
			<p>
				If sign-in does not work, run this on the machine running agentgateway to stop the UI
				requiring sign-in (15000 is the default admin port):
			</p>
			<div className="auth-recovery">
				<code>{uiRecoveryCommand}</code>
				<CopyButton value={uiRecoveryCommand} compact />
			</div>
		</>
	);
}

function requirePolicy(accepts: AuthCredential[]) {
	return { policies: accepts.length ? { requireAuthentication: accepts } : {} };
}

function ordered(values: AuthCredential[]) {
	return credentials.map(item => item.value).filter(value => values.includes(value));
}

function sameSet(a: AuthCredential[], b: AuthCredential[]) {
	return a.length === b.length && a.every(value => b.includes(value));
}
