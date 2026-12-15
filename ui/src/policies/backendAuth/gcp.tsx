import { Input } from 'antd';

import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import {
	type SecretDraft,
	SecretField,
	secretFrom,
	secretToValue
} from '@/policies/backendAuth/common';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export type GcpDraft = {
	type: 'accessToken' | 'idToken';
	audience: string;
	credential: SecretDraft;
};

export function gcpDraftFrom(value: unknown): GcpDraft {
	const gcp = isRecord(value) ? value : {};
	return {
		type: gcp.type === 'idToken' ? 'idToken' : 'accessToken',
		audience: typeof gcp.audience === 'string' ? gcp.audience : '',
		credential: secretFrom(gcp.credential, 'default')
	};
}

export function gcpDraftToValue(draft: GcpDraft): unknown {
	return (
		cleanEmpty({
			type: draft.type === 'idToken' ? 'idToken' : undefined,
			audience: draft.type === 'idToken' ? draft.audience.trim() : undefined,
			credential: secretToValue(draft.credential)
		}) ?? {}
	);
}

export function GcpFields(props: {
	value: GcpDraft;
	help: SchemaHelp;
	onChange: (next: GcpDraft) => void;
}) {
	const patch = (next: Partial<GcpDraft>) => props.onChange({ ...props.value, ...next });
	return (
		<>
			<FieldGroup label="Token" tooltip={props.help.variant('GcpAuth', props.value.type)}>
				<SegmentedControl<GcpDraft['type']>
					ariaLabel="Token"
					value={props.value.type}
					options={[
						{ value: 'accessToken', label: 'Access token' },
						{ value: 'idToken', label: 'ID token' }
					]}
					onChange={type => patch({ type })}
				/>
			</FieldGroup>
			{props.value.type === 'idToken' ? (
				<Field
					label="Audience"
					path="gcp.audience"
					tooltip={props.help.field('BackendAuth', 'gcp.audience')}
				>
					<Input
						value={props.value.audience}
						onChange={event => patch({ audience: event.target.value })}
						placeholder="The destination host"
					/>
				</Field>
			) : null}
			<SecretField
				label="Credential"
				path="gcp.credential"
				tooltip={props.help.field('BackendAuth', 'gcp.credential')}
				defaultLabel="Application Default Credentials"
				value={props.value.credential}
				onChange={credential => patch({ credential })}
				placeholder={'{\n  "type": "service_account",\n  ...\n}'}
				filePlaceholder="/etc/agentgateway/gcp-credentials.json"
				multiline
			/>
		</>
	);
}
