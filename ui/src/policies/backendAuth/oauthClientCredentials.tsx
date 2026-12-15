import { authListValues } from '@/policies/AuthenticationFields';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { AuthSteps, authPairs } from '@/policies/backendAuth/AuthFields';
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
	TokenRequestFields
} from '@/policies/backendAuth/oauth';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { TransformationRow } from '@/policies/TransformationFields';
import type { SchemaHelp } from '@/schemaHelp';

const at = 'oauthClientCredentials';

export type OAuthClientCredentialsDraft = {
	endpoint: EndpointDraft;
	clientAuth: ClientAuthDraft;
	audiences: string[];
	scopes: string[];
	resources: string[];
	additionalParams: TransformationRow[];
	location: AuthorizationLocationDraft;
	cache: CacheDraft;
};

const strings = (value: unknown) =>
	Array.isArray(value) ? value.filter(item => typeof item === 'string') : [];

export function oauthClientCredentialsDraftFrom(value: unknown): OAuthClientCredentialsDraft {
	const auth = isRecord(value) ? value : {};
	return {
		endpoint: endpointDraftFrom(auth),
		clientAuth: clientAuthDraftFrom(auth.clientAuth, 'clientSecretBasic'),
		audiences: strings(auth.audiences),
		scopes: strings(auth.scopes),
		resources: strings(auth.resources),
		additionalParams: isRecord(auth.additionalParams)
			? Object.entries(auth.additionalParams).filter(
					(pair): pair is TransformationRow => typeof pair[1] === 'string'
				)
			: [],
		location: authorizationLocationFrom(auth.authorizationLocation),
		cache: cacheDraftFrom(auth.cache)
	};
}

export function oauthClientCredentialsDraftToValue(draft: OAuthClientCredentialsDraft): unknown {
	const params = authPairs(draft.additionalParams);
	return (
		cleanEmpty({
			...endpointDraftToValue(draft.endpoint),
			clientAuth: clientAuthDraftToValue(draft.clientAuth),
			audiences: authListValues(draft.audiences),
			scopes: authListValues(draft.scopes),
			resources: authListValues(draft.resources),
			additionalParams: params.length ? Object.fromEntries(params) : undefined,
			authorizationLocation: authorizationLocationToValue(draft.location),
			cache: cacheDraftToValue(draft.cache)
		}) ?? {}
	);
}

export function OAuthClientCredentialsFields(props: {
	value: OAuthClientCredentialsDraft;
	help: SchemaHelp;
	onChange: (next: OAuthClientCredentialsDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<OAuthClientCredentialsDraft>) =>
		props.onChange({ ...draft, ...next });
	const tip = (path: string) => props.help.field('OAuthClientCredentialsAuth', path);
	return (
		<AuthSteps
			steps={[
				{
					title: 'Token endpoint',
					summary: draft.endpoint.url,
					content: (
						<EndpointFields
							value={draft.endpoint}
							help={props.help}
							at={at}
							onChange={endpoint => patch({ endpoint })}
						>
							<ClientAuthFields
								value={draft.clientAuth}
								help={props.help}
								at={at}
								required
								secretRequired
								tooltip={tip('clientAuth')}
								onChange={clientAuth => patch({ clientAuth })}
							/>
						</EndpointFields>
					)
				},
				{
					title: 'Token request',
					summary: authListValues(draft.scopes).join(', '),
					content: (
						<TokenRequestFields value={draft} tip={tip} onChange={patch}></TokenRequestFields>
					)
				},
				{
					title: 'Backend token',
					content: (
						<>
							<CredentialLocationSetting
								value={draft.location}
								help={props.help}
								defaultDescription="Default: Authorization: Bearer <token>"
								description="Override where the issued token is sent."
								allowExpression={false}
								onChange={location => patch({ location })}
							/>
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
