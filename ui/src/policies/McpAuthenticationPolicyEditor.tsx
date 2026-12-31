import { Input } from 'antd';
import { useContext, useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup, StatusBanner } from '@/components/Primitives';
import type { LocalMcpAuthentication } from '@/gateway-config';
import {
	AuthList,
	authListValues,
	IssuerField,
	useSigningKeys,
	ValidationMode
} from '@/policies/AuthenticationFields';
import { IdentifyOnlyContext } from '@/policies/IdentifyOnly';
import { PolicySteps } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord, parseYamlText, toYamlMappingText } from '@/policies/policyUtils';
import type { McpAuthenticationDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type AuthMode = 'strict' | 'optional' | 'permissive';

export function McpAuthenticationPolicyEditor(props: {
	formId?: string;
	authentication: McpAuthenticationDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (authentication: McpAuthenticationDraft) => void;
}) {
	const identifyOnly = useContext(IdentifyOnlyContext);
	const keys = useSigningKeys(props.authentication?.jwks);
	const [step, setStep] = useState<number | null>(0);
	const [mode, setMode] = useState<AuthMode>(props.authentication?.mode ?? 'strict');
	const [issuer, setIssuer] = useState(props.authentication?.issuer ?? '');
	const [audiences, setAudiences] = useState(props.authentication?.audiences ?? []);
	const [clientId, setClientId] = useState(props.authentication?.clientId ?? '');
	const [resourceMetadata, setResourceMetadata] = useState(() =>
		toYamlMappingText(props.authentication?.resourceMetadata)
	);
	const [metadataError, setMetadataError] = useState<string | null>(null);
	const [error, setError] = useState<string | null>(null);
	const preview = safeBuild();
	const merged = useMergedEdits(props.authentication, preview);

	function build() {
		return cleanEmpty(
			{
				mode,
				issuer: issuer.trim(),
				audiences: authListValues(audiences),
				clientId: clientId.trim() || null,
				jwks: keys.value,
				resourceMetadata: resourceMetadata.trim() ? parseYamlText(resourceMetadata) : {}
			},
			['resourceMetadata']
		) as McpAuthenticationDraft;
	}

	function safeBuild() {
		try {
			return build();
		} catch {
			// Reported on save.
			return undefined;
		}
	}

	function validateMetadata() {
		try {
			if (resourceMetadata.trim() && !isRecord(parseYamlText(resourceMetadata))) {
				setStep(2);
				setMetadataError('Resource metadata must be a YAML mapping.');
				return false;
			}
			setMetadataError(null);
			setError(null);
			return true;
		} catch (err) {
			setStep(2);
			setError(err instanceof Error ? err.message : 'Invalid MCP authentication policy');
			return false;
		}
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				if (!keys.validate()) setStep(1);
				else if (validateMetadata()) props.onSave(merged.value as McpAuthenticationDraft);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			{identifyOnly ? null : (
				<ValidationMode
					value={mode}
					onChange={setMode}
					tooltip={props.help.field<LocalMcpAuthentication>('LocalMcpAuthentication', 'mode')}
				/>
			)}
			<PolicySteps
				active={step}
				onChange={setStep}
				steps={[
					{
						title: 'Issuer and audiences',
						summary: issuer,
						content: (
							<>
								<IssuerField
									value={issuer}
									onChange={setIssuer}
									onJwksUrl={keys.setUrl}
									tooltip={props.help.field<LocalMcpAuthentication>(
										'LocalMcpAuthentication',
										'issuer'
									)}
								/>
								<AuthList
									label="Audiences"
									noun="audience"
									tooltip={props.help.field<LocalMcpAuthentication>(
										'LocalMcpAuthentication',
										'audiences'
									)}
									values={audiences}
									placeholder="mcp://gateway"
									onChange={setAudiences}
								/>
								<Field
									label="Client ID"
									tooltip={props.help.field<LocalMcpAuthentication>(
										'LocalMcpAuthentication',
										'clientId'
									)}
								>
									<Input
										value={clientId ?? ''}
										onChange={event => setClientId(event.target.value)}
										placeholder="optional OAuth client ID"
									/>
								</Field>
							</>
						)
					},
					{
						title: 'Signing keys',
						validate: keys.validate,
						summary: keys.value ? keys.summary : 'From issuer',
						content: keys.fields(
							props.help.field<LocalMcpAuthentication>('LocalMcpAuthentication', 'jwks')
						)
					},
					{
						title: 'Protected resource metadata',
						validate: validateMetadata,
						summary:
							resourceMetadata.trim() && resourceMetadata.trim() !== '{}' ? 'Configured' : '',
						content: (
							<FieldGroup
								label="Resource metadata YAML"
								tooltip={props.help.field<LocalMcpAuthentication>(
									'LocalMcpAuthentication',
									'resourceMetadata'
								)}
								className={metadataError ? 'invalid' : undefined}
								hint={metadataError ?? undefined}
								path="resourceMetadata"
							>
								<MiniMonacoEditor
									language="yaml"
									value={resourceMetadata}
									invalid={Boolean(metadataError)}
									onChange={setResourceMetadata}
								/>
							</FieldGroup>
						)
					}
				]}
			/>

			{error ? (
				<StatusBanner state="bad" title="Invalid MCP authentication policy">
					{error}
				</StatusBanner>
			) : null}
		</form>
	);
}
