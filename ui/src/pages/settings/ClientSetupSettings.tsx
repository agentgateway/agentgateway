import { useMutation } from '@tanstack/react-query';
import { Input } from 'antd';
import { useState } from 'react';

import { settingsBySource, type UiSettingsResource } from '@/api/configResourcesApi';
import type { ClientOAuthDefaults } from '@/api/runtimeApi';
import {
	callbackUrl,
	clientCallbacks,
	clientUrlError,
	httpWarning,
	isEntraIssuer,
	usesRemoteHttp,
	validClientUrl
} from '@/clientSetup';
import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import { ButtonLink, Field, PageHeader, Panel, StatusBanner } from '@/components/Primitives';
import { useConfigResourcesByKind, useRuntimeInfo, useUpsertConfigResource } from '@/hooks';
import {
	SignInChecklist,
	saveSignInFixes,
	useClientSignInCheck
} from '@/pages/settings/clientSignInCheck';

export function ClientSetupSettingsPage() {
	const runtime = useRuntimeInfo();
	const settingsQuery = useConfigResourcesByKind('ui.settings');
	const settings = settingsBySource(settingsQuery.data?.resources);
	const setup = settings.merged.clientSetup ?? undefined;
	const error = runtime.error ?? settingsQuery.error;
	return (
		<div className="page-stack">
			<PageHeader
				title="Client Setup"
				description="The Client Setup page gives people copy-and-paste instructions for connecting Codex, Claude Code, Cursor and other tools to this gateway. These settings fill in those instructions."
			/>
			{error ? (
				<StatusBanner state="bad" title="Settings unavailable">
					{error.message}
				</StatusBanner>
			) : !runtime.data || !settingsQuery.isSuccess ? null : !runtime.data.config?.ui ? (
				<StatusBanner
					state="info"
					title="Serve the UI from a gateway first"
					action={<ButtonLink to="/settings/ui">UI settings</ButtonLink>}
				>
					These settings are saved with the UI configuration.
				</StatusBanner>
			) : (
				<ClientSetupForm
					key={JSON.stringify(setup)}
					setup={setup}
					fileOwned={
						runtime.data.ui.configStoreMode === 'hybrid' && settings.file?.clientSetup != null
					}
					defaults={runtime.data.ui.clientSetup?.llm?.oauth}
				/>
			)}
		</div>
	);
}

function ClientSetupForm(props: {
	setup: UiSettingsResource['clientSetup'];
	fileOwned: boolean;
	defaults?: ClientOAuthDefaults;
}) {
	const upsert = useUpsertConfigResource();
	const setup = props.setup;
	const oauth = setup?.llm?.oauth;
	const initial = {
		llm: setup?.llm?.baseUrl ?? '',
		mcp: setup?.mcp?.baseUrl ?? '',
		clientId: oauth?.clientId ?? '',
		issuer: oauth?.issuer ?? '',
		scopes: oauth?.scopes?.join(' ') ?? '',
		authorizationUrl: oauth?.authorizationUrl ?? '',
		tokenUrl: oauth?.tokenUrl ?? ''
	};
	const [draft, setDraft] = useState(initial);
	const check = useClientSignInCheck({
		clientId: draft.clientId,
		issuer: draft.issuer,
		scopes: draft.scopes.trim().split(/\s+/).filter(Boolean)
	});
	const inferredIssuer = check.inferredIssuer;
	const issuer = draft.issuer.trim() || inferredIssuer;
	const entra = isEntraIssuer(issuer);
	const [staged, setStaged] = useState<string[]>([]);
	const stagedFixes = check.items.flatMap(item =>
		item.fix && staged.includes(item.fix.id) ? [item.fix] : []
	);
	// A client ID saved without an issuer has no sign-in until the inferred issuer is saved too.
	const missingIssuer = !!oauth?.clientId && !oauth.issuer && !!inferredIssuer;
	const draftChanged = missingIssuer || JSON.stringify(initial) !== JSON.stringify(draft);
	const save = useMutation({
		mutationFn: async () => {
			await saveSignInFixes(stagedFixes);
			if (draftChanged) {
				const clientSetup = draftSetup();
				await upsert.mutateAsync({
					kind: 'ui.settings',
					value: clientSetup ? { clientSetup } : {}
				});
			}
		},
		onSuccess: () => setStaged([])
	});
	const [metadataError, setMetadataError] = useState('');
	function importMetadata(text: string) {
		setMetadataError('');
		if (!text.trim()) return;
		try {
			const metadata = JSON.parse(text);
			const trim = (value: unknown) => String(value ?? '').replace(/\/+$/, '');
			if (trim(metadata?.issuer) !== trim(issuer)) {
				setMetadataError('This document is for a different identity provider than the URL above.');
				return;
			}
			const { authorization_endpoint: authorizationUrl, token_endpoint: tokenUrl } = metadata;
			if (
				typeof authorizationUrl !== 'string' ||
				typeof tokenUrl !== 'string' ||
				!validClientUrl(authorizationUrl) ||
				!validClientUrl(tokenUrl)
			) {
				setMetadataError('This document has no usable authorization_endpoint and token_endpoint.');
				return;
			}
			setDraft({ ...draft, authorizationUrl, tokenUrl });
		} catch {
			setMetadataError('Paste the whole document, from the first { to the last }.');
		}
	}

	const defaults = issuer === props.defaults?.issuer ? props.defaults : undefined;
	const dirty = draftChanged || stagedFixes.length > 0;
	const invalid = (key: keyof typeof initial) => {
		const value = draft[key].trim();
		if (!value || key === 'scopes' || key === 'clientId') return undefined;
		return clientUrlError(value);
	};
	const hasInvalid = (Object.keys(initial) as Array<keyof typeof initial>).some(invalid);

	function draftSetup(): UiSettingsResource['clientSetup'] {
		const llm = draft.llm.trim();
		const mcp = draft.mcp.trim();
		const oauth = {
			clientId: draft.clientId.trim() || undefined,
			issuer: draft.issuer.trim() || (draft.clientId.trim() ? inferredIssuer : '') || undefined,
			scopes: draft.scopes.trim() ? draft.scopes.trim().split(/\s+/) : undefined,
			authorizationUrl: draft.authorizationUrl.trim() || undefined,
			tokenUrl: draft.tokenUrl.trim() || undefined
		};
		const hasOAuth = Object.values(oauth).some(Boolean);
		if (!llm && !mcp && !hasOAuth) return undefined;
		return {
			llm:
				llm || hasOAuth
					? { baseUrl: llm || undefined, oauth: hasOAuth ? oauth : undefined }
					: undefined,
			mcp: mcp ? { baseUrl: mcp } : undefined
		};
	}

	function field(key: keyof typeof draft, label: string, placeholder: string, hint?: string) {
		const error = invalid(key);
		return (
			<Field label={label} className={error ? 'invalid' : undefined} hint={error ?? hint}>
				<Input
					disabled={props.fileOwned || save.isPending}
					placeholder={placeholder}
					value={draft[key]}
					onChange={event => setDraft({ ...draft, [key]: event.target.value })}
				/>
			</Field>
		);
	}

	const clientId = draft.clientId.trim();
	const showIssuerField =
		!inferredIssuer || (!!initial.issuer.trim() && initial.issuer.trim() !== inferredIssuer);

	return (
		<>
			{props.fileOwned && (
				<StatusBanner state="info" title="Set in the configuration file">
					These settings are in the configuration file, which is read-only in hybrid mode. Edit the
					file to change them.
				</StatusBanner>
			)}
			<section className="policy-page-section">
				<h3>Gateway addresses</h3>
				<Panel className="client-defaults">
					<p className="policy-schema-description">
						The URLs people&apos;s tools use to reach the gateway. Leave them blank if people reach
						the gateway at the same address as this UI.
					</p>
					<div className="form-grid">
						{field(
							'llm',
							'LLM gateway URL',
							'https://ai.example.com',
							'Include any path your proxy adds, but not /v1.'
						)}
						{field(
							'mcp',
							'MCP gateway URL',
							'https://mcp.example.com',
							'Include any path your proxy adds, but not /mcp.'
						)}
					</div>
				</Panel>
			</section>

			<section className="policy-page-section">
				<h3>Browser sign-in (optional)</h3>
				<Panel className="client-defaults">
					<p className="policy-schema-description">
						Let people sign in to Codex, Claude Code and OpenCode with their work account instead of
						pasting an API key. In your identity provider, register a desktop (native) app without a
						client secret, using the authorization code flow with PKCE, and add these redirect URLs:
					</p>
					<dl className="client-callbacks">
						{Object.values(clientCallbacks).map(client => {
							const url = callbackUrl(client);
							return (
								<div key={client.name}>
									<dt>{client.name}</dt>
									<dd>
										<code>{url}</code>
										<CopyButton layout="icon" value={url} />
									</dd>
								</div>
							);
						})}
					</dl>
					{entra && (
						<p className="policy-schema-description">
							Microsoft Entra also needs an API scope. On the gateway&apos;s app registration, open
							Expose an API, add a scope such as{' '}
							<code>api://&lt;gateway app client ID&gt;/access</code>, and enter it under Advanced
							sign-in settings below. In the same app&apos;s manifest, set{' '}
							<code>requestedAccessTokenVersion</code> to <code>2</code>.
						</p>
					)}
					<div className="form-grid">
						{field(
							'clientId',
							'Client ID',
							'For example agentgateway-cli',
							showIssuerField
								? undefined
								: `Apps sign in at ${issuer}, from your SSO settings. To use a different identity provider, open Advanced sign-in settings.`
						)}
						{showIssuerField &&
							field(
								'issuer',
								'Identity provider URL',
								'https://login.example.com',
								'The issuer URL shown in your identity provider.'
							)}
					</div>
					{clientId && (
						<SignInChecklist
							items={check.items}
							staged={staged}
							onToggle={id =>
								setStaged(ids =>
									ids.includes(id) ? ids.filter(item => item !== id) : [...ids, id]
								)
							}
						/>
					)}

					<details className="schema-details" open={entra}>
						<summary>Advanced sign-in settings</summary>
						{!showIssuerField &&
							field(
								'issuer',
								'Different identity provider URL',
								inferredIssuer,
								'Only if apps sign in somewhere other than your SSO settings.'
							)}
						{field(
							'scopes',
							'Scopes',
							entra
								? 'api://<gateway app client ID>/access offline_access'
								: 'openid offline_access',
							'Separate scopes with spaces. Leave blank to request openid and offline_access.'
						)}
						<p className="policy-schema-description">
							Codex also needs the authorization and token URLs. They are filled in automatically
							when they match your SSO settings.
						</p>
						{validClientUrl(issuer) &&
							(!(draft.authorizationUrl || defaults?.authorizationUrl) ||
								!(draft.tokenUrl || defaults?.tokenUrl)) && (
								<>
									<p className="policy-schema-description">
										To fill both, open your{' '}
										<a
											href={`${issuer.replace(/\/+$/, '')}/.well-known/openid-configuration`}
											target="_blank"
											rel="noreferrer"
										>
											identity provider&apos;s settings document
										</a>{' '}
										and paste its contents here.
									</p>
									<Input
										aria-label="Identity provider settings document"
										placeholder="Paste the JSON document"
										value=""
										onChange={event => importMetadata(event.target.value)}
									/>
									{metadataError && <p role="alert">{metadataError}</p>}
								</>
							)}
						<div className="form-grid">
							{field(
								'authorizationUrl',
								'Authorization URL',
								(!oauth?.authorizationUrl && defaults?.authorizationUrl) || 'Optional'
							)}
							{field(
								'tokenUrl',
								'Token URL',
								(!oauth?.tokenUrl && defaults?.tokenUrl) || 'Optional'
							)}
						</div>
					</details>
				</Panel>
			</section>

			{[
				draft.llm,
				draft.mcp,
				issuer,
				draft.authorizationUrl || (!oauth?.authorizationUrl && defaults?.authorizationUrl) || '',
				draft.tokenUrl || (!oauth?.tokenUrl && defaults?.tokenUrl) || ''
			].some(usesRemoteHttp) && (
				<StatusBanner state="warn" title="Unencrypted connection">
					{httpWarning}
				</StatusBanner>
			)}
			{missingIssuer && !stagedFixes.length && (
				<StatusBanner state="warn" title="Save to finish sign-in setup">
					Apps can't sign in until the identity provider URL is saved with the client ID.
				</StatusBanner>
			)}
			{dirty && (
				<ConfigDiffSaveActions
					diffTitle="Client Setup changes"
					saveLabel="Save"
					saving={save.isPending}
					saveDisabled={hasInvalid}
					resourceDiff={() => ({
						original: Object.assign(
							{ 'Client Setup': setup ?? null },
							...stagedFixes.map(fix => fix.original)
						),
						modified: Object.assign(
							{ 'Client Setup': draftChanged ? (draftSetup() ?? null) : (setup ?? null) },
							...stagedFixes.map(fix => fix.modified)
						)
					})}
					onSave={() => save.mutate()}
					onCancel={() => {
						setDraft(initial);
						setStaged([]);
					}}
				/>
			)}
			{save.isError && (
				<StatusBanner state="bad" title="Save failed">
					{save.error.message}
				</StatusBanner>
			)}
		</>
	);
}
