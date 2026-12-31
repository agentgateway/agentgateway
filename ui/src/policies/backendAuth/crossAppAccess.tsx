import { Input } from 'antd';

import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { AuthList, authListValues } from '@/policies/AuthenticationFields';
import { AuthSteps } from '@/policies/backendAuth/AuthFields';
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
	const value = (cleanEmpty(
		{
			identityProvider: serverDraftToValue(draft.identityProvider),
			resourceAuthorizationServer: serverDraftToValue(draft.resourceServer),
			audience: draft.audience.trim(),
			resources: authListValues(draft.resources),
			scopes: authListValues(draft.scopes),
			subjectToken: tokenSourceDraftToValue(draft.subjectToken),
			cache: cacheDraftToValue(draft.cache)
		},
		['policies']
	) ?? {}) as Record<string, unknown>;
	const customScopes = authListValues(draft.accessTokenScopes);
	if (draft.accessTokenScopesMode === 'none') value.accessTokenScopes = [];
	else if (draft.accessTokenScopesMode === 'custom' && customScopes.length)
		value.accessTokenScopes = customScopes;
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
		<AuthSteps
			steps={[
				{
					title: 'Identity provider',
					summary: draft.identityProvider.endpoint.url,
					content: (
						<>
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
						</>
					)
				},
				{
					title: 'Resource authorization server',
					summary: draft.resourceServer.endpoint.url,
					content: (
						<ServerFields
							value={draft.resourceServer}
							help={props.help}
							at="crossAppAccess.resourceAuthorizationServer"
							onChange={resourceServer => patch({ resourceServer })}
						/>
					)
				},
				{
					title: 'Token request',
					summary: draft.audience,
					content: (
						<>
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
							<AuthList
								label="Resources"
								noun="resource"
								tooltip={tip('resources')}
								values={draft.resources}
								placeholder="https://api.resource.example.com"
								onChange={resources => patch({ resources })}
							/>
							<AuthList
								label="Scopes"
								noun="scope"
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
								<AuthList
									label="Custom access token scopes"
									noun="scope"
									values={draft.accessTokenScopes}
									placeholder="read:data"
									onChange={accessTokenScopes => patch({ accessTokenScopes })}
								/>
							) : null}
							<CacheFields
								value={draft.cache}
								help={props.help}
								onChange={cache => patch({ cache })}
							/>
						</>
					)
				}
			]}
		/>
	);
}

function ServerFields(props: {
	value: ServerDraft;
	help: SchemaHelp;
	at: string;
	onChange: (next: ServerDraft) => void;
}) {
	return (
		<EndpointFields
			value={props.value.endpoint}
			help={props.help}
			at={props.at}
			onChange={endpoint => props.onChange({ ...props.value, endpoint })}
		>
			<ClientAuthFields
				value={props.value.clientAuth}
				help={props.help}
				at={props.at}
				required
				onChange={clientAuth => props.onChange({ ...props.value, clientAuth })}
			/>
		</EndpointFields>
	);
}
