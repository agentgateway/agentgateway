import { Input } from 'antd';

import { EnumSelector } from '@/components/EnumSelector';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { SecretInput } from '@/components/SecretInput';
import { AuthList, authListValues } from '@/policies/AuthenticationFields';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type AzureMode =
	'implicit' | 'clientSecret' | 'managedIdentity' | 'workloadIdentity' | 'developerImplicit';
type IdentityKind = 'system' | 'clientId' | 'objectId' | 'resourceId';

export type AzureDraft = {
	mode: AzureMode;
	tenantId: string;
	clientId: string;
	clientSecret: string;
	identityKind: IdentityKind;
	identity: string;
	scopes: string[];
};

const str = (value: unknown) => (typeof value === 'string' ? value : '');

export function azureDraftFrom(value: unknown): AzureDraft {
	const azure = isRecord(value) ? value : {};
	const explicit = isRecord(azure.explicitConfig) ? azure.explicitConfig : {};
	const secret = isRecord(explicit.clientSecret) ? explicit.clientSecret : undefined;
	const managed = isRecord(explicit.managedIdentity) ? explicit.managedIdentity : undefined;
	const assigned = isRecord(managed?.userAssignedIdentity) ? managed.userAssignedIdentity : {};
	const identityKind =
		(['clientId', 'objectId', 'resourceId'] as const).find(key => key in assigned) ?? 'system';
	return {
		mode: secret
			? 'clientSecret'
			: managed
				? 'managedIdentity'
				: 'workloadIdentity' in explicit
					? 'workloadIdentity'
					: 'developerImplicit' in azure
						? 'developerImplicit'
						: 'implicit',
		tenantId: str(secret?.tenant_id),
		clientId: str(secret?.client_id),
		clientSecret: str(secret?.client_secret),
		identityKind,
		identity: identityKind === 'system' ? '' : str(assigned[identityKind]),
		scopes: Array.isArray(azure.scopes) ? azure.scopes.map(str) : []
	};
}

export function azureDraftToValue(draft: AzureDraft): unknown {
	const credentials = (() => {
		switch (draft.mode) {
			case 'implicit':
				return { implicit: {} };
			case 'developerImplicit':
				return { developerImplicit: {} };
			case 'workloadIdentity':
				return { explicitConfig: { workloadIdentity: {} } };
			case 'clientSecret':
				return {
					explicitConfig: {
						clientSecret: {
							tenant_id: draft.tenantId.trim(),
							client_id: draft.clientId.trim(),
							client_secret: draft.clientSecret
						}
					}
				};
			case 'managedIdentity':
				return {
					explicitConfig: {
						managedIdentity: {
							userAssignedIdentity:
								draft.identityKind === 'system' || !draft.identity.trim()
									? undefined
									: { [draft.identityKind]: draft.identity.trim() }
						}
					}
				};
		}
	})();
	return cleanEmpty({ ...credentials, scopes: authListValues(draft.scopes) });
}

export function AzureFields(props: {
	value: AzureDraft;
	help: SchemaHelp;
	onChange: (next: AzureDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<AzureDraft>) => props.onChange({ ...draft, ...next });
	return (
		<>
			<FieldGroup label="Credentials">
				<EnumSelector<AzureMode>
					ariaLabel="Credentials"
					value={draft.mode}
					options={[
						{
							value: 'implicit',
							label: 'Auto-detect',
							description: props.help.variant(
								'AzureAuth',
								'implicit',
								'Workload identity on Kubernetes, managed identity on Azure VMs, developer tools locally.'
							)
						},
						{
							value: 'clientSecret',
							label: 'Client secret',
							description: props.help.variant(
								'AzureAuth',
								'clientSecret',
								'A service principal with a client secret.'
							)
						},
						{
							value: 'managedIdentity',
							label: 'Managed identity',
							description: props.help.variant(
								'AzureAuth',
								'managedIdentity',
								'The system-assigned or a user-assigned managed identity.'
							)
						},
						{
							value: 'workloadIdentity',
							label: 'Workload identity',
							description: props.help.variant(
								'AzureAuth',
								'workloadIdentity',
								'Federated credentials from Kubernetes workload identity.'
							)
						},
						{
							value: 'developerImplicit',
							label: 'Developer tools',
							description: props.help.variant(
								'AzureAuth',
								'developerImplicit',
								'Azure CLI and other local tools. For development only.'
							)
						}
					]}
					onChange={mode => patch({ mode })}
				/>
			</FieldGroup>
			<AzureIdentityFields {...props} />
			<AuthList
				label="Scopes"
				noun="scope"
				tooltip={props.help.field('AzureAuth', 'scopes')}
				values={draft.scopes}
				placeholder="https://cognitiveservices.azure.com/.default"
				hint={
					draft.scopes.some(scope => scope.trim())
						? undefined
						: 'Inferred from the backend hostname.'
				}
				onChange={scopes => patch({ scopes })}
			/>
		</>
	);
}

export function AzureIdentityFields(props: {
	value: AzureDraft;
	help: SchemaHelp;
	onChange: (next: AzureDraft) => void;
}) {
	const draft = props.value;
	const patch = (next: Partial<AzureDraft>) => props.onChange({ ...draft, ...next });
	return (
		<>
			{draft.mode === 'clientSecret' ? (
				<>
					<div className="form-grid">
						<Field
							label="Tenant ID"
							missing={!draft.tenantId.trim()}
							path="azure.explicitConfig.clientSecret.tenant_id"
						>
							<Input
								value={draft.tenantId}
								onChange={event => patch({ tenantId: event.target.value })}
								placeholder="00000000-0000-0000-0000-000000000000"
							/>
						</Field>
						<Field
							label="Client ID"
							missing={!draft.clientId.trim()}
							path="azure.explicitConfig.clientSecret.client_id"
						>
							<Input
								value={draft.clientId}
								onChange={event => patch({ clientId: event.target.value })}
								placeholder="00000000-0000-0000-0000-000000000000"
							/>
						</Field>
					</div>
					<Field
						label="Client secret"
						missing={!draft.clientSecret.trim()}
						path="azure.explicitConfig.clientSecret.client_secret"
					>
						<SecretInput
							value={draft.clientSecret}
							onChange={event => patch({ clientSecret: event.target.value })}
						/>
					</Field>
				</>
			) : null}
			{draft.mode === 'managedIdentity' ? (
				<FieldGroup
					label="Identity"
					missing={draft.identityKind === 'system' ? undefined : !draft.identity.trim()}
					tooltip={props.help.field(
						'AzureAuth',
						'explicitConfig.managedIdentity.userAssignedIdentity'
					)}
				>
					<div className="policy-editor-stack compact">
						<SegmentedControl<IdentityKind>
							ariaLabel="Identity"
							value={draft.identityKind}
							options={[
								{ value: 'system', label: 'System-assigned' },
								{ value: 'clientId', label: 'Client ID' },
								{ value: 'objectId', label: 'Object ID' },
								{ value: 'resourceId', label: 'Resource ID' }
							]}
							onChange={identityKind => patch({ identityKind })}
						/>
						{draft.identityKind === 'system' ? null : (
							<Input
								aria-label="User-assigned identity"
								value={draft.identity}
								onChange={event => patch({ identity: event.target.value })}
								placeholder={
									draft.identityKind === 'resourceId'
										? '/subscriptions/.../userAssignedIdentities/agentgateway'
										: '00000000-0000-0000-0000-000000000000'
								}
							/>
						)}
					</div>
				</FieldGroup>
			) : null}
		</>
	);
}
