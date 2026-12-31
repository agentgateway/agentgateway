import { Input, InputNumber } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { BodyOptions, ExtAuthz } from '@/gateway-config';
import { HeaderNameList, uniqueNames } from '@/policies/InlineRows';
import {
	hasUnsupportedTarget,
	OptionCheckbox,
	TargetFields,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySteps } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import { buildTransformation, celInput, ExpressionFields } from '@/policies/TransformationFields';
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
	const [step, setStep] = useState<number | null>(0);
	const [attempted, setAttempted] = useState(false);
	const errors: string[] = [];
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
	const [grpcContext, setGrpcContext] = useState(() => Object.entries(grpc.context ?? {}));
	const [grpcMetadata, setGrpcMetadata] = useState(() => Object.entries(grpc.metadata ?? {}));
	const [httpPath, setHttpPath] = useState(http.path ?? '');
	const [httpRedirect, setHttpRedirect] = useState(http.redirect ?? '');
	const [includeResponseHeaders, setIncludeResponseHeaders] = useState(
		http.includeResponseHeaders ?? []
	);
	const [addRequestHeaders, setAddRequestHeaders] = useState(() =>
		Object.entries(http.addRequestHeaders ?? {})
	);
	const [httpMetadata, setHttpMetadata] = useState(() => Object.entries(http.metadata ?? {}));
	const context =
		protocolMode === 'grpc' ? buildTransformation(grpcContext, 'gRPC context', errors, true) : null;
	const metadata = buildTransformation(
		protocolMode === 'grpc' ? grpcMetadata : httpMetadata,
		'metadata',
		errors
	);
	const headers =
		protocolMode === 'http'
			? buildTransformation(addRequestHeaders, 'request headers', errors)
			: null;
	const requestHeaders = uniqueNames(includeRequestHeaders);
	const preview = buildExtAuthz();
	const merged = useMergedEdits(props.extAuthz, preview);

	if (unsupportedTarget) {
		return <UnsupportedInForm supports="host targets" />;
	}

	function buildExtAuthz() {
		return cleanEmpty(
			{
				...target,
				failureMode:
					failureMode === 'denyWithStatus' ? { denyWithStatus: denyStatus } : failureMode,
				includeRequestHeaders: requestHeaders,
				includeRequestBody: includeBody
					? {
							maxRequestBytes: maxRequestBytes === '' ? undefined : Number(maxRequestBytes),
							allowPartialMessage: allowPartialMessage ? true : undefined,
							packAsBytes: protocolMode === 'grpc' && packAsBytes ? true : undefined
						}
					: undefined,
				protocol:
					protocolMode === 'grpc'
						? {
								grpc: {
									context,
									// Without metadata the gateway forwards JWT claims, so an
									// emptied map stays.
									metadata: metadata ?? (grpc.metadata ? {} : undefined)
								}
							}
						: {
								http: {
									path: httpPath,
									redirect: httpRedirect,
									includeResponseHeaders: uniqueNames(includeResponseHeaders),
									addRequestHeaders: headers,
									metadata
								}
							}
			},
			['policies']
		) as ExtAuthzDraft;
	}

	function validateSettings() {
		setAttempted(true);
		if (errors.length) setStep(2);
		return !errors.length;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				if (validateSettings()) props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<PolicySteps
				active={step}
				onChange={setStep}
				steps={[
					{
						title: 'Target',
						summary: target.host,
						content: (
							<TargetFields
								value={target}
								tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'host')}
								onChange={setTarget}
							>
								<FieldGroup
									label="Protocol"
									tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol')}
								>
									<SegmentedControl
										ariaLabel="Protocol"
										value={protocolMode}
										options={[
											{ value: 'grpc', label: 'gRPC' },
											{ value: 'http', label: 'HTTP' }
										]}
										onChange={setProtocolMode}
									/>
								</FieldGroup>
								<FieldGroup
									label="Failure mode"
									tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'failureMode')}
								>
									<SegmentedControl
										ariaLabel="Failure mode"
										value={failureMode}
										options={[
											{ value: 'deny', label: 'Deny' },
											{ value: 'allow', label: 'Allow' },
											{ value: 'denyWithStatus', label: 'Deny with status' }
										]}
										onChange={setFailureMode}
									/>
								</FieldGroup>
								{failureMode === 'denyWithStatus' ? (
									<Field
										label="Deny status"
										tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'failureMode.denyWithStatus')}
									>
										<InputNumber
											value={denyStatus}
											onChange={value => setDenyStatus(Number(value ?? 0))}
										/>
									</Field>
								) : null}
							</TargetFields>
						)
					},
					{
						title: 'Request',
						summary: [requestHeaders.join(', '), includeBody ? 'Body' : '']
							.filter(Boolean)
							.join(' · '),
						content: (
							<>
								<HeaderNameList
									label="Include request headers"
									tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestHeaders')}
									values={includeRequestHeaders}
									placeholder="Header name"
									hint={
										!requestHeaders.length
											? protocolMode === 'grpc'
												? 'By default, all request headers are sent.'
												: 'By default, only Authorization is sent.'
											: undefined
									}
									onChange={setIncludeRequestHeaders}
								/>
								<OptionCheckbox
									checked={includeBody}
									onChange={setIncludeBody}
									title="Include request body"
									description={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestBody')}
								/>
								{includeBody ? (
									<div className="form-grid">
										<Field
											label="Max request bytes"
											tooltip={props.help.field<BodyOptions>('BodyOptions', 'maxRequestBytes')}
										>
											<InputNumber
												value={maxRequestBytes === '' ? null : maxRequestBytes}
												onChange={value => setMaxRequestBytes(value == null ? '' : Number(value))}
												placeholder="8192"
											/>
										</Field>
										<FieldGroup
											label="Body options"
											tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'includeRequestBody')}
										>
											<OptionCheckbox
												checked={allowPartialMessage}
												onChange={setAllowPartialMessage}
												title="Allow partial message"
												description={props.help.field<BodyOptions>(
													'BodyOptions',
													'allowPartialMessage'
												)}
											/>
											{protocolMode === 'grpc' && (
												<OptionCheckbox
													checked={packAsBytes}
													onChange={setPackAsBytes}
													title="Pack as bytes"
													description={props.help.field<BodyOptions>('BodyOptions', 'packAsBytes')}
												/>
											)}
										</FieldGroup>
									</div>
								) : null}
							</>
						)
					},
					{
						title: protocolMode === 'grpc' ? 'gRPC settings' : 'HTTP settings',
						validate: validateSettings,
						content: (
							<>
								{attempted && errors.length > 0 && <div className="field-error">{errors[0]}</div>}
								{protocolMode === 'grpc' ? (
									<>
										<FieldGroup
											label="Context"
											tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.grpc.context')}
										>
											<ExpressionFields
												value={grpcContext}
												noun="context entry"
												keyPlaceholder="Key"
												plain
												onChange={setGrpcContext}
											/>
										</FieldGroup>
										<FieldGroup
											label="Metadata"
											tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.grpc.metadata')}
										>
											<ExpressionFields value={grpcMetadata} metadata onChange={setGrpcMetadata} />
										</FieldGroup>
									</>
								) : (
									<>
										<FieldGroup
											label="Path expression"
											tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.path')}
										>
											<Input.TextArea
												{...celInput}
												aria-label="Path expression"
												value={httpPath}
												onChange={event => setHttpPath(event.target.value)}
												placeholder={'"/oauth2/auth"'}
											/>
										</FieldGroup>
										<FieldGroup
											label="Redirect expression"
											tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.redirect')}
										>
											<Input.TextArea
												{...celInput}
												aria-label="Redirect expression"
												value={httpRedirect}
												onChange={event => setHttpRedirect(event.target.value)}
												placeholder={'"/oauth2/start?rd=" + request.path'}
											/>
										</FieldGroup>
										<HeaderNameList
											label="Include response headers"
											tooltip={props.help.field<ExtAuthz>(
												'ExtAuthz',
												'protocol.http.includeResponseHeaders'
											)}
											values={includeResponseHeaders}
											placeholder="Header name"
											onChange={setIncludeResponseHeaders}
										/>
										<FieldGroup
											label="Add request headers"
											tooltip={props.help.field<ExtAuthz>(
												'ExtAuthz',
												'protocol.http.addRequestHeaders'
											)}
										>
											<ExpressionFields
												value={addRequestHeaders}
												noun="header"
												keyPlaceholder="Header name"
												onChange={setAddRequestHeaders}
											/>
										</FieldGroup>
										<FieldGroup
											label="Metadata"
											tooltip={props.help.field<ExtAuthz>('ExtAuthz', 'protocol.http.metadata')}
										>
											<ExpressionFields value={httpMetadata} metadata onChange={setHttpMetadata} />
										</FieldGroup>
									</>
								)}
							</>
						)
					}
				]}
			/>
		</form>
	);
}

function failureModeFrom(value: ExtAuthzDraft['failureMode'] | undefined): FailureMode {
	if (value === 'allow' || value === 'deny') return value;
	if (value && typeof value === 'object') return 'denyWithStatus';
	return 'deny';
}
