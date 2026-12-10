import { Input } from 'antd';
import { Gauge, Send, Tags } from 'lucide-react';
import { useState } from 'react';

import { UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { StringBoolFloat, TracingConfig } from '@/gateway-config';
import { tr } from '@/i18n';
import { ListEditor } from '@/policies/ListEditor';
import {
	hasUnsupportedTarget,
	KeyValueEditor,
	TargetEditor,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type Protocol = 'grpc' | 'http';

export const otlpProtocolOptions: Array<{ value: Protocol; label: string }> = [
	{ value: 'grpc', label: 'gRPC' },
	{ value: 'http', label: 'HTTP' }
];

export function TracingPolicyEditor(props: {
	formId?: string;
	tracing: TracingConfig | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: TracingConfig) => void;
}) {
	const original = props.tracing;
	const [target, setTarget] = useState(() => targetFrom(original, 'localhost:4317'));
	const [protocol, setProtocol] = useState<Protocol>(original?.protocol ?? 'grpc');
	const [path, setPath] = useState(original?.path ?? '');
	const [randomSampling, setRandomSampling] = useState(samplingText(original?.randomSampling));
	const [clientSampling, setClientSampling] = useState(samplingText(original?.clientSampling));
	const [parentNotSampled, setParentNotSampled] = useState(
		samplingText(original?.parentNotSampled)
	);
	const [filter, setFilter] = useState(original?.filter ?? '');
	const [attributes, setAttributes] = useState(original?.attributes ?? {});
	const [resources, setResources] = useState(original?.resources ?? {});
	const [remove, setRemove] = useState(original?.remove ?? []);

	const merged = useMergedEdits(
		original,
		cleanEmpty({
			...target,
			protocol,
			path: protocol === 'http' ? path.trim() : undefined,
			randomSampling: samplingValue(randomSampling),
			clientSampling: samplingValue(clientSampling),
			parentNotSampled: samplingValue(parentNotSampled),
			filter: filter.trim(),
			attributes: Object.keys(attributes).length ? attributes : undefined,
			resources: Object.keys(resources).length ? resources : undefined,
			remove
		}) as TracingConfig
	);
	const policy = merged.value;

	if (hasUnsupportedTarget(original)) {
		return <UnsupportedInForm supports={tr('policies.common.unsupportedHostTargets')} />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(policy);
			}}
		>
			<TargetEditor
				value={target}
				help={props.help}
				tooltip={tr('policies.tracing.collectorAddressTooltip')}
				onChange={setTarget}
			/>
			<PolicySection
				icon={<Send size={17} />}
				title={tr('policies.tracing.exportTitle')}
				description={tr('policies.tracing.exportDescription')}
			>
				<div className="form-grid">
					<FieldGroup
						label={tr('policies.common.protocol')}
						tooltip={props.help.field<TracingConfig>('TracingConfig', 'protocol')}
					>
						<EnumSelector
							ariaLabel={tr('policies.common.protocol')}
							value={protocol}
							options={otlpProtocolOptions}
							schema={props.help.fieldNode<TracingConfig>('TracingConfig', 'protocol')}
							onChange={setProtocol}
						/>
					</FieldGroup>
					{protocol === 'http' ? (
						<Field
							label={tr('policies.common.path')}
							tooltip={props.help.field<TracingConfig>('TracingConfig', 'path')}
						>
							<Input
								value={path}
								onChange={event => setPath(event.target.value)}
								placeholder="/v1/traces"
							/>
						</Field>
					) : null}
				</div>
			</PolicySection>
			<PolicySection
				icon={<Gauge size={17} />}
				title={tr('policies.tracing.samplingTitle')}
				description={tr('policies.tracing.samplingDescription')}
			>
				<div className="form-grid">
					<Field
						label={tr('policies.tracing.randomSampling')}
						tooltip={props.help.field<TracingConfig>('TracingConfig', 'randomSampling')}
					>
						<Input
							className="mono-input"
							value={randomSampling}
							onChange={event => setRandomSampling(event.target.value)}
							placeholder="0.1"
						/>
					</Field>
					<Field
						label={tr('policies.tracing.clientSampling')}
						tooltip={props.help.field<TracingConfig>('TracingConfig', 'clientSampling')}
					>
						<Input
							className="mono-input"
							value={clientSampling}
							onChange={event => setClientSampling(event.target.value)}
							placeholder="true"
						/>
					</Field>
					<Field
						label={tr('policies.tracing.parentNotSampled')}
						tooltip={props.help.field<TracingConfig>('TracingConfig', 'parentNotSampled')}
					>
						<Input
							className="mono-input"
							value={parentNotSampled}
							onChange={event => setParentNotSampled(event.target.value)}
							placeholder="false"
						/>
					</Field>
				</div>
				<FieldGroup
					label={tr('policies.tracing.filter')}
					tooltip={props.help.field<TracingConfig>('TracingConfig', 'filter')}
				>
					<MiniMonacoEditor
						className="micro"
						language="cel"
						value={filter}
						onChange={setFilter}
						placeholder="response.code >= 500"
					/>
				</FieldGroup>
			</PolicySection>
			<PolicySection
				icon={<Tags size={17} />}
				title={tr('policies.tracing.attributesTitle')}
				description={tr('policies.tracing.attributesDescription')}
			>
				<KeyValueEditor
					label={tr('policies.tracing.spanAttributes')}
					tooltip={props.help.field<TracingConfig>('TracingConfig', 'attributes')}
					values={attributes}
					keyPlaceholder="http.route"
					valuePlaceholder="request.path"
					valueKind="cel"
					onChange={setAttributes}
				/>
				<KeyValueEditor
					label={tr('policies.tracing.resourceAttributes')}
					tooltip={props.help.field<TracingConfig>('TracingConfig', 'resources')}
					values={resources}
					keyPlaceholder="service.name"
					valuePlaceholder={'"agentgateway"'}
					valueKind="cel"
					quickKeys={['service.name', 'deployment.environment']}
					onChange={setResources}
				/>
				<ListEditor
					label={tr('policies.tracing.removeAttributes')}
					tooltip={props.help.field<TracingConfig>('TracingConfig', 'remove')}
					values={remove}
					placeholder="http.user_agent"
					onChange={setRemove}
				/>
			</PolicySection>
		</form>
	);
}

function samplingText(value: StringBoolFloat | null | undefined) {
	return value === null || value === undefined ? '' : String(value);
}

function samplingValue(text: string): StringBoolFloat | undefined {
	const value = text.trim();
	if (!value) return undefined;
	if (value === 'true') return true;
	if (value === 'false') return false;
	const number = Number(value);
	return Number.isFinite(number) ? number : value;
}
