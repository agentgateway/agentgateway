import { InputNumber } from 'antd';
import { ShieldCheck } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { BodyOptions, ExtAuthz } from '@/gateway-config';
import { tr } from '@/i18n';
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
		return <UnsupportedInForm supports={tr('policies.common.unsupportedHostTargets')} />;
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
				title={tr('policies.extAuthz.behaviorTitle')}
				description={tr('policies.extAuthz.behaviorDescription')}
			>
				<div className="form-grid">
					<FieldGroup
						label={tr('policies.common.protocol')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol')}
					>
						<EnumSelector
							ariaLabel={tr('policies.common.protocol')}
							value={protocolMode}
							schema={props.help.fieldNode<ExtAuthz>('ExtAuthz', 'protocol')}
							labels={{ grpc: 'gRPC', http: 'HTTP' }}
							onChange={setProtocolMode}
						/>
					</FieldGroup>
					<FieldGroup
						label={tr('policies.common.failureMode')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'failureMode')}
					>
						<EnumSelector
							ariaLabel={tr('policies.common.failureMode')}
							value={failureMode}
							options={[
								{ value: 'deny', label: tr('policies.extAuthz.failureDeny') },
								{ value: 'allow', label: tr('policies.extAuthz.failureAllow') },
								{ value: 'denyWithStatus', label: tr('policies.extAuthz.failureDenyWithStatus') }
							]}
							schema={props.help.fieldNode<ExtAuthz>('ExtAuthz', 'failureMode')}
							onChange={setFailureMode}
						/>
					</FieldGroup>
				</div>
				{failureMode === 'denyWithStatus' ? (
					<Field
						label={tr('policies.extAuthz.denyStatus')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'failureMode.denyWithStatus')}
					>
						<InputNumber value={denyStatus} onChange={value => setDenyStatus(Number(value ?? 0))} />
					</Field>
				) : null}
				<ListEditor
					label={tr('policies.extAuthz.includeRequestHeaders')}
					tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestHeaders')}
					values={includeRequestHeaders}
					placeholder="authorization"
					onChange={setIncludeRequestHeaders}
				/>
				<OptionCheckbox
					checked={includeBody}
					onChange={setIncludeBody}
					title={tr('policies.extAuthz.includeRequestBody')}
					description={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestBody')}
				/>
				{includeBody ? (
					<div className="form-grid">
						<Field
							label={tr('policies.extAuthz.maxRequestBytes')}
							tooltip={props.help.field<BodyOptions>('BodyOptions', 'maxRequestBytes')}
						>
							<InputNumber
								value={maxRequestBytes === '' ? null : maxRequestBytes}
								onChange={value => setMaxRequestBytes(value == null ? '' : Number(value))}
								placeholder="8192"
							/>
						</Field>
						<FieldGroup
							label={tr('policies.extAuthz.bodyOptions')}
							tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestBody')}
						>
							<OptionCheckbox
								checked={allowPartialMessage}
								onChange={setAllowPartialMessage}
								title={tr('policies.extAuthz.allowPartialMessage')}
								description={props.help.field<BodyOptions>('BodyOptions', 'allowPartialMessage')}
							/>
							<OptionCheckbox
								checked={packAsBytes}
								onChange={setPackAsBytes}
								title={tr('policies.extAuthz.packAsBytes')}
								description={props.help.field<BodyOptions>('BodyOptions', 'packAsBytes')}
							/>
						</FieldGroup>
					</div>
				) : null}
			</PolicySection>

			{protocolMode === 'grpc' ? (
				<PolicySection
					icon={<ShieldCheck size={17} />}
					title={tr('policies.extAuthz.grpcDetailsTitle')}
					description={tr('policies.extAuthz.grpcDetailsDescription')}
				>
					<KeyValueEditor
						label={tr('policies.extAuthz.context')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.grpc.context')}
						values={grpcContext}
						keyPlaceholder={tr('policies.common.key')}
						valuePlaceholder={tr('policies.common.value')}
						onChange={setGrpcContext}
					/>
					<KeyValueEditor
						label={tr('policies.common.metadata')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.grpc.metadata')}
						values={grpcMetadata}
						keyPlaceholder={tr('policies.common.key')}
						valuePlaceholder={tr('policies.common.celExpression')}
						valueKind="cel"
						onChange={setGrpcMetadata}
					/>
				</PolicySection>
			) : (
				<PolicySection
					icon={<ShieldCheck size={17} />}
					title={tr('policies.extAuthz.httpDetailsTitle')}
					description={tr('policies.extAuthz.httpDetailsDescription')}
				>
					<FieldGroup
						label={tr('policies.extAuthz.pathExpression')}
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
						label={tr('policies.extAuthz.redirectExpression')}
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
						label={tr('policies.extAuthz.includeResponseHeaders')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.includeResponseHeaders')}
						values={includeResponseHeaders}
						placeholder="x-auth-request-user"
						onChange={setIncludeResponseHeaders}
					/>
					<KeyValueEditor
						label={tr('policies.extAuthz.addRequestHeaders')}
						tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.addRequestHeaders')}
						values={addRequestHeaders}
						keyPlaceholder="x-forwarded-host"
						valuePlaceholder="request.host"
						valueKind="cel"
						onChange={setAddRequestHeaders}
					/>
					<KeyValueEditor
						label={tr('policies.common.metadata')}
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
