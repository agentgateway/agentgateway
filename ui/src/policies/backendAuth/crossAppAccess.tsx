import { Input } from 'antd';
import { Building2, Fingerprint, Send } from 'lucide-react';

import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import {
	type CacheDraft,
	CacheFields,
	type ClientAuthDraft,
	ClientAuthFields,
	cacheDraftFrom,
	cacheDraftToValue,
	clientAuthDraftFrom,
	clientAuthDraftToValue,
	type EndpointDraft,
	EndpointFields,
	endpointDraftFrom,
	endpointDraftToValue,
	type TokenSourceDraft,
	TokenSourceFields,
	tokenSourceDraftFrom,
	tokenSourceDraftToValue
} from '@/policies/backendAuth/oauth';
import { ListEditor } from '@/policies/ListEditor';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type ServerDraft = { endpoint: EndpointDraft; clientAuth: ClientAuthDraft };

export type CrossAppAccessDraft = {
	identityProvider: ServerDraft;
	resourceServer: ServerDraft;
	audience: string;
	resources: string[];
	scopes: string[];
	accessTokenScopesMode: 'inherit' | 'custom' | 'none';
	accessTokenScopes: string[];
	subjectToken: TokenSourceDraft;
	cache: CacheDraft;
};

const strings = (value: unknown) =>
	Array.isArray(value) ? value.filter(item => typeof item === 'string') : [];

function serverDraftFrom(value: unknown): ServerDraft {
	const server = isRecord(value) ? value : {};
	return {
		endpoint: endpointDraftFrom(server),
		clientAuth: clientAuthDraftFrom(server.clientAuth, 'clientSecretBasic')
	};
}

function serverDraftToValue(draft: ServerDraft) {
	return {
		...endpointDraftToValue(draft.endpoint),
		clientAuth: clientAuthDraftToValue(draft.clientAuth)
	};
}

export function crossAppAccessDraftFrom(value: unknown): CrossAppAccessDraft {
	const auth = isRecord(value) ? value : {};
	const accessTokenScopes = Array.isArray(auth.accessTokenScopes)
		? strings(auth.accessTokenScopes)
		: undefined;
	return {
		identityProvider: serverDraftFrom(auth.identityProvider),
		resourceServer: serverDraftFrom(auth.resourceAuthorizationServer),
		audience: typeof auth.audience === 'string' ? auth.audience : '',
		resources: strings(auth.resources),
		scopes: strings(auth.scopes),
		accessTokenScopesMode: !accessTokenScopes
			? 'inherit'
			: accessTokenScopes.length
				? 'custom'
				: 'none',
		accessTokenScopes: accessTokenScopes ?? [],
		subjectToken: tokenSourceDraftFrom(auth.subjectToken),
		cache: cacheDraftFrom(auth.cache)
	};
}

export function crossAppAccessDraftToValue(draft: CrossAppAccessDraft): unknown {
	const value = (cleanEmpty({
		identityProvider: serverDraftToValue(draft.identityProvider),
		resourceAuthorizationServer: serverDraftToValue(draft.resourceServer),
		audience: draft.audience.trim(),
		resources: draft.resources,
		scopes: draft.scopes,
		subjectToken: tokenSourceDraftToValue(draft.subjectToken),
		cache: cacheDraftToValue(draft.cache)
	}) ?? {}) as Record<string, unknown>;
	if (draft.accessTokenScopesMode === 'none') value.accessTokenScopes = [];
	else if (draft.accessTokenScopesMode === 'custom' && draft.accessTokenScopes.length)
		value.accessTokenScopes = draft.accessTokenScopes;
	return value;
}

export function CrossAppAccessFields(props: {
	value: CrossAppAccessDraft;
	help: SchemaHelp;
	onChange: (next: CrossAppAccessDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<CrossAppAccessDraft>) => props.onChange({ ...draft, ...next });
	const tip = (path: string) => props.help.field('CrossAppAccessAuth', path);
	return (
		<>
			<PolicySection
				icon={<Fingerprint size={17} />}
				title="Identity provider"
				description="Exchanges the user's ID token for an identity assertion (ID-JAG)."
			>
				<ServerFields
					value={draft.identityProvider}
					help={props.help}
					at="crossAppAccess.identityProvider"
					onChange={identityProvider => patch({ identityProvider })}
				/>
				<TokenSourceFields
					label="Subject token"
					tooltip={tip('subjectToken')}
					value={draft.subjectToken}
					help={props.help}
					defaultDescription="Default: an OpenID Connect ID token from Authorization: Bearer."
					tokenTypePlaceholder="urn:ietf:params:oauth:token-type:id_token"
					tokenTypeTooltip={props.help.field('CrossAppAccessSubjectToken', 'tokenType')}
					onChange={subjectToken => patch({ subjectToken })}
				/>
			</PolicySection>
			<PolicySection
				icon={<Building2 size={17} />}
				title="Resource authorization server"
				description="Exchanges the identity assertion for the backend access token."
			>
				<ServerFields
					value={draft.resourceServer}
					help={props.help}
					at="crossAppAccess.resourceAuthorizationServer"
					onChange={resourceServer => patch({ resourceServer })}
				/>
			</PolicySection>
			<PolicySection
				icon={<Send size={17} />}
				title="Token request"
				description="The resource the assertion is for, and the scopes requested."
			>
				<Field
					label="Audience"
					path="crossAppAccess.audience"
					tooltip={tip('audience')}
					missing={!draft.audience.trim()}
				>
					<Input
						value={draft.audience}
						onChange={event => patch({ audience: event.target.value })}
						placeholder="https://auth.resource.example.com"
					/>
				</Field>
				<ListEditor
					label="Resources"
					tooltip={tip('resources')}
					values={draft.resources}
					placeholder="https://api.resource.example.com"
					onChange={resources => patch({ resources })}
				/>
				<ListEditor
					label="Scopes"
					tooltip={tip('scopes')}
					values={draft.scopes}
					placeholder="read:data"
					onChange={scopes => patch({ scopes })}
				/>
				<FieldGroup label="Access token scopes" tooltip={tip('accessTokenScopes')}>
					<SegmentedControl<CrossAppAccessDraft['accessTokenScopesMode']>
						ariaLabel="Access token scopes"
						value={draft.accessTokenScopesMode}
						options={[
							{ value: 'inherit', label: 'Same as scopes' },
							{ value: 'custom', label: 'Custom' },
							{ value: 'none', label: 'None', description: 'Omit scope' }
						]}
						onChange={accessTokenScopesMode => patch({ accessTokenScopesMode })}
					/>
				</FieldGroup>
				{draft.accessTokenScopesMode === 'custom' ? (
					<ListEditor
						label="Custom access token scopes"
						values={draft.accessTokenScopes}
						placeholder="read:data"
						onChange={accessTokenScopes => patch({ accessTokenScopes })}
					/>
				) : null}
				<CacheFields value={draft.cache} help={props.help} onChange={cache => patch({ cache })} />
			</PolicySection>
		</>
	);
}

function ServerFields(props: {
	value: ServerDraft;
	help: SchemaHelp;
	at: string;
	onChange: (next: ServerDraft) => void;
}) {
	return (
		<>
			<EndpointFields
				value={props.value.endpoint}
				help={props.help}
				at={props.at}
				onChange={endpoint => props.onChange({ ...props.value, endpoint })}
			/>
			<ClientAuthFields
				value={props.value.clientAuth}
				help={props.help}
				at={props.at}
				required
				onChange={clientAuth => props.onChange({ ...props.value, clientAuth })}
			/>
		</>
	);
}
