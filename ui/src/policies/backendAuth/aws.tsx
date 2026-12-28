import { Input } from 'antd';

import { CloudRegionCombobox } from '@/components/CloudRegionCombobox';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { SecretInput } from '@/components/SecretInput';
import type { AwsAssumeRole } from '@/gateway-config';
import { AssumeRoleSetting } from '@/policies/backendAuth/AssumeRoleSetting';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export type AwsDraft = {
	mode: 'ambient' | 'keys';
	accessKeyId: string;
	secretAccessKey: string;
	sessionToken: string;
	region: string;
	serviceName: string;
	assumeRole: AwsAssumeRole | null;
};

const str = (value: unknown) => (typeof value === 'string' ? value : '');

export function awsDraftFrom(value: unknown): AwsDraft {
	const aws = isRecord(value) ? value : {};
	return {
		mode: 'accessKeyId' in aws ? 'keys' : 'ambient',
		accessKeyId: str(aws.accessKeyId),
		secretAccessKey: str(aws.secretAccessKey),
		sessionToken: str(aws.sessionToken),
		region: str(aws.region),
		serviceName: str(aws.serviceName),
		assumeRole: isRecord(aws.assumeRole) ? (aws.assumeRole as unknown as AwsAssumeRole) : null
	};
}

export function awsDraftToValue(draft: AwsDraft): unknown {
	const shared = { region: draft.region.trim(), serviceName: draft.serviceName.trim() };
	if (draft.mode === 'keys') {
		return cleanEmpty({
			accessKeyId: draft.accessKeyId.trim(),
			secretAccessKey: draft.secretAccessKey,
			sessionToken: draft.sessionToken,
			...shared
		});
	}
	return cleanEmpty({ ...shared, assumeRole: draft.assumeRole ?? undefined }) ?? {};
}

export function AwsFields(props: {
	value: AwsDraft;
	help: SchemaHelp;
	onChange: (next: AwsDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<AwsDraft>) => props.onChange({ ...draft, ...next });
	const tip = (path: string) => props.help.field('AwsAuth', path);
	return (
		<>
			<FieldGroup
				label="Credentials"
				tooltip={props.help.variant(
					'AwsAuth',
					draft.mode === 'keys' ? 'accessKeyId' : 'assumeRole'
				)}
			>
				<SegmentedControl<AwsDraft['mode']>
					ariaLabel="Credentials"
					value={draft.mode}
					options={[
						{ value: 'ambient', label: 'Ambient' },
						{ value: 'keys', label: 'Access keys' }
					]}
					onChange={mode => patch({ mode })}
				/>
			</FieldGroup>
			{draft.mode === 'keys' ? (
				<>
					<div className="form-grid">
						<Field
							label="Access key ID"
							missing={!draft.accessKeyId.trim()}
							path="aws.accessKeyId"
							tooltip={tip('accessKeyId')}
						>
							<Input
								value={draft.accessKeyId}
								onChange={event => patch({ accessKeyId: event.target.value })}
								placeholder="AKIA..."
							/>
						</Field>
						<Field
							label="Secret access key"
							missing={!draft.secretAccessKey.trim()}
							path="aws.secretAccessKey"
							tooltip={tip('secretAccessKey')}
						>
							<SecretInput
								value={draft.secretAccessKey}
								onChange={event => patch({ secretAccessKey: event.target.value })}
							/>
						</Field>
					</div>
					<Field
						label="Session token"
						path="aws.sessionToken"
						tooltip={tip('sessionToken')}
						hint="Only for temporary credentials."
					>
						<SecretInput
							value={draft.sessionToken}
							onChange={event => patch({ sessionToken: event.target.value })}
						/>
					</Field>
				</>
			) : null}
			<div className="form-grid">
				<Field
					label="Region"
					path="aws.region"
					tooltip={props.help.field(
						'AwsAuth',
						'region',
						"AWS SigV4 signing region. Unset uses the backend's region, or the ambient one."
					)}
				>
					<CloudRegionCombobox
						cloud="aws"
						ariaLabel="Region"
						value={draft.region}
						onChange={region => patch({ region })}
						placeholder="us-east-1"
					/>
				</Field>
				<Field label="Service name" path="aws.serviceName" tooltip={tip('serviceName')}>
					<Input
						value={draft.serviceName}
						onChange={event => patch({ serviceName: event.target.value })}
						placeholder="bedrock"
					/>
				</Field>
			</div>
			{draft.mode === 'ambient' ? (
				<AssumeRoleSetting
					value={draft.assumeRole}
					help={props.help}
					onChange={assumeRole => patch({ assumeRole })}
				/>
			) : null}
		</>
	);
}
