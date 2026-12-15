import { KeyRound, Send, Server } from 'lucide-react';

import { Audiences, audienceValues } from '@/policies/AuthenticationFields';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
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
	endpointDraftToValue
} from '@/policies/backendAuth/oauth';
import { ListEditor } from '@/policies/ListEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const at = 'oauthClientCredentials';

export type OAuthClientCredentialsDraft = {
	endpoint: EndpointDraft;
	clientAuth: ClientAuthDraft;
	audiences: string[];
	scopes: string[];
	resources: string[];
	additionalParams: Record<string, string>;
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
			? (Object.fromEntries(
					Object.entries(auth.additionalParams).filter(([, v]) => typeof v === 'string')
				) as Record<string, string>)
			: {},
		location: authorizationLocationFrom(auth.authorizationLocation),
		cache: cacheDraftFrom(auth.cache)
	};
}

export function oauthClientCredentialsDraftToValue(draft: OAuthClientCredentialsDraft): unknown {
	return (
		cleanEmpty({
			...endpointDraftToValue(draft.endpoint),
			clientAuth: clientAuthDraftToValue(draft.clientAuth),
			audiences: audienceValues(draft.audiences),
			scopes: draft.scopes,
			resources: draft.resources,
			additionalParams: Object.keys(draft.additionalParams).length
				? draft.additionalParams
				: undefined,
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
		<>
			<PolicySection
				icon={<Server size={17} />}
				title="Token endpoint"
				description="The authorization server the gateway calls for a backend token."
			>
				<EndpointFields
					value={draft.endpoint}
					help={props.help}
					at={at}
					onChange={endpoint => patch({ endpoint })}
				/>
				<ClientAuthFields
					value={draft.clientAuth}
					help={props.help}
					at={at}
					required
					secretRequired
					tooltip={tip('clientAuth')}
					onChange={clientAuth => patch({ clientAuth })}
				/>
			</PolicySection>
			<PolicySection
				icon={<Send size={17} />}
				title="Token request"
				description="What the gateway sends to the token endpoint."
			>
				<ListEditor
					label="Scopes"
					tooltip={tip('scopes')}
					values={draft.scopes}
					placeholder="read:data"
					onChange={scopes => patch({ scopes })}
				/>
				<Audiences
					tooltip={tip('audiences')}
					values={draft.audiences}
					placeholder="https://api.example.com"
					onChange={audiences => patch({ audiences })}
				/>
				<ListEditor
					label="Resources"
					tooltip={tip('resources')}
					values={draft.resources}
					placeholder="https://api.example.com/v1"
					onChange={resources => patch({ resources })}
				/>
				<KeyValueEditor
					label="Additional parameters"
					tooltip={tip('additionalParams')}
					values={draft.additionalParams}
					keyPlaceholder="tenant"
					valuePlaceholder={'"acme"'}
					valueKind="cel"
					onChange={additionalParams => patch({ additionalParams })}
				/>
			</PolicySection>
			<PolicySection
				icon={<KeyRound size={17} />}
				title="Backend token"
				description="Where the issued token goes, and how long responses are cached."
			>
				<CredentialLocationSetting
					value={draft.location}
					help={props.help}
					defaultDescription="Default: Authorization: Bearer <token>"
					description="Override where the issued token is sent."
					allowExpression={false}
					onChange={location => patch({ location })}
				/>
				<CacheFields value={draft.cache} help={props.help} onChange={cache => patch({ cache })} />
			</PolicySection>
		</>
	);
}
