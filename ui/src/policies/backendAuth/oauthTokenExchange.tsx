import { Input } from 'antd';

import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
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
	TokenRequestFields,
	type TokenSourceDraft,
	TokenSourceFields,
	tokenSourceDraftFrom,
	tokenSourceDraftToValue
} from '@/policies/backendAuth/oauth';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { TransformationRow } from '@/policies/TransformationFields';
import type { SchemaHelp } from '@/schemaHelp';

const at = 'oauthTokenExchange';
const accessTokenType = 'urn:ietf:params:oauth:token-type:access_token';

export type OAuthTokenExchangeDraft = {
	endpoint: EndpointDraft;
	clientAuth: ClientAuthDraft;
	grantType: 'tokenExchange' | 'jwtBearer';
	subjectToken: TokenSourceDraft;
	actor: boolean;
	actorToken: TokenSourceDraft;
	enforceMayAct: boolean;
	audiences: string[];
	scopes: string[];
	resources: string[];
	requestedTokenType: string;
	additionalParams: TransformationRow[];
	location: AuthorizationLocationDraft;
	cache: CacheDraft;
};

const strings = (value: unknown) =>
	Array.isArray(value) ? value.filter(item => typeof item === 'string') : [];

export function oauthTokenExchangeDraftFrom(value: unknown): OAuthTokenExchangeDraft {
	const auth = isRecord(value) ? value : {};
	const actor = isRecord(auth.actorToken) ? auth.actorToken : undefined;
	const actorToken = tokenSourceDraftFrom(actor);
	return {
		endpoint: endpointDraftFrom(auth),
		clientAuth: clientAuthDraftFrom(auth.clientAuth, 'none'),
		grantType: auth.grantType === 'jwtBearer' ? 'jwtBearer' : 'tokenExchange',
		subjectToken: tokenSourceDraftFrom(auth.subjectToken),
		actor: Boolean(actor),
		// An actor token has no default source.
		actorToken: actor
			? actorToken
			: { ...actorToken, source: { ...actorToken.source, mode: 'header' } },
		enforceMayAct: actor?.enforceMayAct === true,
		audiences: strings(auth.audiences),
		scopes: strings(auth.scopes),
		resources: strings(auth.resources),
		requestedTokenType: typeof auth.requestedTokenType === 'string' ? auth.requestedTokenType : '',
		additionalParams: isRecord(auth.additionalParams)
			? Object.entries(auth.additionalParams).filter(
					(pair): pair is TransformationRow => typeof pair[1] === 'string'
				)
			: [],
		location: authorizationLocationFrom(auth.authorizationLocation),
		cache: cacheDraftFrom(auth.cache)
	};
}

export function oauthTokenExchangeDraftToValue(draft: OAuthTokenExchangeDraft): unknown {
	const exchange = draft.grantType === 'tokenExchange';
	const params = authPairs(draft.additionalParams);
	return (
		cleanEmpty(
			{
				...endpointDraftToValue(draft.endpoint),
				clientAuth: clientAuthDraftToValue(draft.clientAuth),
				grantType: draft.grantType,
				subjectToken: tokenSourceDraftToValue(draft.subjectToken),
				actorToken:
					exchange && draft.actor
						? {
								...tokenSourceDraftToValue(draft.actorToken),
								enforceMayAct: draft.enforceMayAct || undefined
							}
						: undefined,
				audiences: authListValues(draft.audiences),
				scopes: authListValues(draft.scopes),
				resources: authListValues(draft.resources),
				requestedTokenType: exchange ? draft.requestedTokenType.trim() : undefined,
				additionalParams: params.length ? Object.fromEntries(params) : undefined,
				authorizationLocation: authorizationLocationToValue(draft.location),
				cache: cacheDraftToValue(draft.cache)
			},
			['policies']
		) ?? {}
	);
}

export function OAuthTokenExchangeFields(props: {
	value: OAuthTokenExchangeDraft;
	help: SchemaHelp;
	onChange: (next: OAuthTokenExchangeDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<OAuthTokenExchangeDraft>) => props.onChange({ ...draft, ...next });
	const tip = (path: string) => props.help.field('OAuthTokenExchangeAuth', path);
	const exchange = draft.grantType === 'tokenExchange';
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
								onChange={clientAuth => patch({ clientAuth })}
							/>
						</EndpointFields>
					)
				},
				{
					title: 'Incoming tokens',
					summary: exchange ? 'Token exchange' : 'JWT bearer',
					content: (
						<>
							<FieldGroup
								label="Grant type"
								tooltip="Token exchange (RFC 8693) sends the incoming token as subject_token and supports an actor token. JWT bearer (RFC 7523) sends a signed JWT as assertion."
							>
								<SegmentedControl<OAuthTokenExchangeDraft['grantType']>
									ariaLabel="Grant type"
									value={draft.grantType}
									options={[
										{ value: 'tokenExchange', label: 'Token exchange' },
										{ value: 'jwtBearer', label: 'JWT bearer' }
									]}
									onChange={grantType => patch({ grantType })}
								/>
							</FieldGroup>
							<TokenSourceFields
								label="Subject token"
								tooltip={tip('subjectToken')}
								value={draft.subjectToken}
								help={props.help}
								defaultDescription={`Default: Authorization: Bearer token, sent as ${exchange ? 'subject_token' : 'assertion'}.`}
								tokenTypePlaceholder={accessTokenType}
								tokenTypeTooltip={props.help.field('TokenSpec', 'tokenType')}
								onChange={subjectToken => patch({ subjectToken })}
							/>
							{exchange ? (
								<FieldGroup label="Actor token" tooltip={tip('actorToken')}>
									<OptionCheckbox
										checked={draft.actor}
										onChange={actor => patch({ actor })}
										title="Send an actor token"
										description="Delegation: the actor acts on behalf of the subject."
									/>
								</FieldGroup>
							) : null}
							{exchange && draft.actor ? (
								<>
									<TokenSourceFields
										label="Actor token"
										value={draft.actorToken}
										help={props.help}
										defaultDescription="Choose where the actor token is read from."
										tokenTypePlaceholder={accessTokenType}
										tokenTypeTooltip={props.help.field('ActorTokenSpec', 'tokenType')}
										onChange={actorToken => patch({ actorToken })}
									/>
									<OptionCheckbox
										checked={draft.enforceMayAct}
										onChange={enforceMayAct => patch({ enforceMayAct })}
										title="Enforce may_act"
										description="Require the subject's may_act claim to authorize the actor."
									/>
								</>
							) : null}
						</>
					)
				},
				{
					title: 'Token request',
					summary: authListValues(draft.scopes).join(', '),
					content: (
						<TokenRequestFields value={draft} tip={tip} onChange={patch}>
							{exchange && (
								<Field label="Requested token type" tooltip={tip('requestedTokenType')}>
									<Input
										value={draft.requestedTokenType}
										onChange={event => patch({ requestedTokenType: event.target.value })}
										placeholder="Not sent"
									/>
								</Field>
							)}
						</TokenRequestFields>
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
								description="Override where the exchanged token is sent."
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
