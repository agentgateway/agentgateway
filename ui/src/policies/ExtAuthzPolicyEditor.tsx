import { InputNumber } from 'antd';
import { ShieldCheck } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { BodyOptions, ExtAuthz } from '@/gateway-config';
import { useLocale } from '@/i18n';
import { ListEditor } from '@/policies/ListEditor';
import {
	hasUnsupportedTarget,
	KeyValueEditor,
	OptionCheckbox,
	TargetEditor,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import type { ExtAuthzDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type ProtocolMode = 'grpc' | 'http';
type FailureMode = 'deny' | 'allow' | 'denyWithStatus';

export function ExtAuthzPolicyEditor(props: {
	formId?: string;
	extAuthz: ExtAuthzDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: ExtAuthzDraft) => void;
}) {
	const { t } = useLocale();
	const unsupportedTarget = hasUnsupportedTarget(props.extAuthz);
	const [target, setTarget] = useState(() => targetFrom(props.extAuthz));
	const [protocolMode, setProtocolMode] = useState<ProtocolMode>(
		props.extAuthz?.protocol && 'http' in props.extAuthz.protocol ? 'http' : 'grpc'
	);
	const [failureMode, setFailureMode] = useState<FailureMode>(
		failureModeFrom(props.extAuthz?.failureMode)
	);
	const [denyStatus, setDenyStatus] = useState(
		typeof props.extAuthz?.failureMode === 'object'
			? props.extAuthz.failureMode.denyWithStatus
			: 403
	);
	const [includeRequestHeaders, setIncludeRequestHeaders] = useState(
		props.extAuthz?.includeRequestHeaders ?? []
	);
	const [includeBody, setIncludeBody] = useState(Boolean(props.extAuthz?.includeRequestBody));
	const [maxRequestBytes, setMaxRequestBytes] = useState(
		props.extAuthz?.includeRequestBody?.maxRequestBytes ?? ''
	);
	const [allowPartialMessage, setAllowPartialMessage] = useState(
		Boolean(props.extAuthz?.includeRequestBody?.allowPartialMessage)
	);
	const [packAsBytes, setPackAsBytes] = useState(
		Boolean(props.extAuthz?.includeRequestBody?.packAsBytes)
	);
	const grpc =
		props.extAuthz?.protocol && 'grpc' in props.extAuthz.protocol
			? props.extAuthz.protocol.grpc
			: {};
	const http =
		props.extAuthz?.protocol && 'http' in props.extAuthz.protocol
			? props.extAuthz.protocol.http
			: {};
	const [grpcContext, setGrpcContext] = useState(grpc.context ?? {});
	const [grpcMetadata, setGrpcMetadata] = useState(grpc.metadata ?? {});
	const [httpPath, setHttpPath] = useState(http.path ?? '');
	const [httpRedirect, setHttpRedirect] = useState(http.redirect ?? '');
	const [includeResponseHeaders, setIncludeResponseHeaders] = useState(
		http.includeResponseHeaders ?? []
	);
	const [addRequestHeaders, setAddRequestHeaders] = useState(http.addRequestHeaders ?? {});
	const [httpMetadata, setHttpMetadata] = useState(http.metadata ?? {});
	const preview = buildExtAuthz();
	const merged = useMergedEdits(props.extAuthz, preview);

	if (unsupportedTarget) {
		return <UnsupportedInForm supports="host targets" />;
	}

	function buildExtAuthz() {
		return cleanEmpty({
			...target,
			failureMode: failureMode === 'denyWithStatus' ? { denyWithStatus: denyStatus } : failureMode,
			includeRequestHeaders,
			includeRequestBody: includeBody
				? {
						maxRequestBytes: maxRequestBytes === '' ? undefined : Number(maxRequestBytes),
						allowPartialMessage: allowPartialMessage ? true : undefined,
						packAsBytes: packAsBytes ? true : undefined
					}
				: undefined,
			protocol:
				protocolMode === 'grpc'
					? {
							grpc: {
								context: Object.keys(grpcContext).length ? grpcContext : undefined,
								// Without metadata the gateway forwards JWT claims, so an
								// emptied map stays.
								metadata:
									Object.keys(grpcMetadata).length || grpc.metadata ? grpcMetadata : undefined
							}
						}
					: {
							http: {
								path: httpPath,
								redirect: httpRedirect,
								includeResponseHeaders,
								addRequestHeaders: Object.keys(addRequestHeaders).length
									? addRequestHeaders
									: undefined,
								metadata: Object.keys(httpMetadata).length ? httpMetadata : undefined
							}
						}
		}) as ExtAuthzDraft;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<TargetEditor
				value={target}
				help={props.help}
				tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'host')}
				onChange={setTarget}
			/>
			<PolicySection
				icon={<ShieldCheck size={17} />}
				title={t('Authorization behavior')}
				description={t('Choose protocol and fail-open/fail-closed behavior.')}
			>
				<div className="form-grid">
					<FieldGroup
						label={t('Protocol')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol')}
					>
						<EnumSelector
							ariaLabel={t('Protocol')}
							value={protocolMode}
							schema={props.help.fieldNode<ExtAuthz>('ExtAuthz', 'protocol')}
							labels={{ grpc: 'gRPC', http: 'HTTP' }}
							onChange={setProtocolMode}
						/>
					</FieldGroup>
					<FieldGroup
						label={t('Failure mode')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'failureMode')}
					>
						<EnumSelector
							ariaLabel={t('Failure mode')}
							value={failureMode}
							options={[
								{ value: 'deny', label: t('Deny') },
								{ value: 'allow', label: t('Allow') },
								{ value: 'denyWithStatus', label: t('Deny with status') }
							]}
							schema={props.help.fieldNode<ExtAuthz>('ExtAuthz', 'failureMode')}
							onChange={setFailureMode}
						/>
					</FieldGroup>
				</div>
				{failureMode === 'denyWithStatus' ? (
					<Field
						label={t('Deny status')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'failureMode.denyWithStatus')}
					>
						<InputNumber value={denyStatus} onChange={value => setDenyStatus(Number(value ?? 0))} />
					</Field>
				) : null}
				<ListEditor
					label={t('Include request headers')}
					tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestHeaders')}
					values={includeRequestHeaders}
					placeholder="authorization"
					onChange={setIncludeRequestHeaders}
				/>
				<OptionCheckbox
					checked={includeBody}
					onChange={setIncludeBody}
					title={t('Include request body')}
					description={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestBody')}
				/>
				{includeBody ? (
					<div className="form-grid">
						<Field
							label={t('Max request bytes')}
							tooltip={props.help.field<BodyOptions>('BodyOptions', 'maxRequestBytes')}
						>
							<InputNumber
								value={maxRequestBytes === '' ? null : maxRequestBytes}
								onChange={value => setMaxRequestBytes(value == null ? '' : Number(value))}
								placeholder="8192"
							/>
						</Field>
						<FieldGroup
							label={t('Body options')}
							tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestBody')}
						>
							<OptionCheckbox
								checked={allowPartialMessage}
								onChange={setAllowPartialMessage}
								title={t('Allow partial message')}
								description={props.help.field<BodyOptions>('BodyOptions', 'allowPartialMessage')}
							/>
							<OptionCheckbox
								checked={packAsBytes}
								onChange={setPackAsBytes}
								title={t('Pack as bytes')}
								description={props.help.field<BodyOptions>('BodyOptions', 'packAsBytes')}
							/>
						</FieldGroup>
					</div>
				) : null}
			</PolicySection>

			{protocolMode === 'grpc' ? (
				<PolicySection
					icon={<ShieldCheck size={17} />}
					title={t('gRPC details')}
					description={t(
						'Context extensions are static values; metadata values are CEL expressions.'
					)}
				>
					<KeyValueEditor
						label={t('Context')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.grpc.context')}
						values={grpcContext}
						keyPlaceholder="key"
						valuePlaceholder="value"
						onChange={setGrpcContext}
					/>
					<KeyValueEditor
						label={t('Metadata')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.grpc.metadata')}
						values={grpcMetadata}
						keyPlaceholder="key"
						valuePlaceholder="CEL expression"
						valueKind="cel"
						onChange={setGrpcMetadata}
					/>
				</PolicySection>
			) : (
				<PolicySection
					icon={<ShieldCheck size={17} />}
					title={t('HTTP details')}
					description={t('Configure the authorization request and response metadata extraction.')}
				>
					<FieldGroup
						label={t('Path expression')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.path')}
					>
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={httpPath}
							onChange={setHttpPath}
							placeholder={'"/oauth2/auth"'}
						/>
					</FieldGroup>
					<FieldGroup
						label={t('Redirect expression')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.redirect')}
					>
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={httpRedirect}
							onChange={setHttpRedirect}
							placeholder={'"/oauth2/start?rd=" + request.path'}
						/>
					</FieldGroup>
					<ListEditor
						label={t('Include response headers')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.includeResponseHeaders')}
						values={includeResponseHeaders}
						placeholder="x-auth-request-user"
						onChange={setIncludeResponseHeaders}
					/>
					<KeyValueEditor
						label={t('Add request headers')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.addRequestHeaders')}
						values={addRequestHeaders}
						keyPlaceholder="x-forwarded-host"
						valuePlaceholder="request.host"
						valueKind="cel"
						onChange={setAddRequestHeaders}
					/>
					<KeyValueEditor
						label={t('Metadata')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.metadata')}
						values={httpMetadata}
						keyPlaceholder="user"
						valuePlaceholder={'response.headers["x-auth-request-user"]'}
						valueKind="cel"
						onChange={setHttpMetadata}
					/>
				</PolicySection>
			)}
		</form>
	);
}

function failureModeFrom(value: ExtAuthzDraft['failureMode'] | undefined): FailureMode {
	if (value === 'allow' || value === 'deny') return value;
	if (value && typeof value === 'object') return 'denyWithStatus';
	return 'deny';
}
