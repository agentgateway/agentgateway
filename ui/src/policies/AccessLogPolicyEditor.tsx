import { Input } from 'antd';
import { Database, ScrollText, Send } from 'lucide-react';
import { useState } from 'react';

import { UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { LoggingPolicy, OtlpLoggingConfig } from '@/gateway-config';
import { useLocale } from '@/i18n';
import { ListEditor } from '@/policies/ListEditor';
import {
	hasUnsupportedTarget,
	KeyValueEditor,
	OptionCheckbox,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import { otlpProtocolOptions } from '@/policies/TracingPolicyEditor';
import type { SchemaHelp } from '@/schemaHelp';

type Preset = 'default' | 'otel';
type LlmMode = 'default' | 'metadata' | 'full';

export function AccessLogPolicyEditor(props: {
	formId?: string;
	accessLog: LoggingPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: LoggingPolicy) => void;
}) {
	const { t } = useLocale();
	const original = props.accessLog;
	const [preset, setPreset] = useState<Preset>(original?.preset ?? 'default');
	const [filter, setFilter] = useState(original?.filter ?? '');
	const [add, setAdd] = useState(original?.add ?? {});
	const [remove, setRemove] = useState(original?.remove ?? []);
	const [otlpEnabled, setOtlpEnabled] = useState(Boolean(original?.otlp));
	const [otlpHost, setOtlpHost] = useState(() => targetFrom(original?.otlp, 'localhost:4317').host);
	const [otlpProtocol, setOtlpProtocol] = useState(original?.otlp?.protocol ?? 'grpc');
	const [otlpPath, setOtlpPath] = useState(original?.otlp?.path ?? '');
	const [otlpFilter, setOtlpFilter] = useState(original?.otlp?.filter ?? '');
	const [llmMode, setLlmMode] = useState<LlmMode>(original?.database?.llm ?? 'default');
	const [databaseAdd, setDatabaseAdd] = useState(original?.database?.add ?? {});

	const merged = useMergedEdits(
		original,
		cleanEmpty({
			preset: preset === 'otel' ? 'otel' : undefined,
			filter: filter.trim(),
			add: Object.keys(add).length ? add : undefined,
			remove,
			otlp: otlpEnabled
				? ({
						host: otlpHost.trim(),
						protocol: otlpProtocol,
						path: otlpProtocol === 'http' ? otlpPath.trim() : undefined,
						filter: otlpFilter.trim()
					} as OtlpLoggingConfig)
				: undefined,
			database:
				llmMode !== 'default' || Object.keys(databaseAdd).length
					? {
							llm: llmMode === 'default' ? undefined : llmMode,
							add: Object.keys(databaseAdd).length ? databaseAdd : undefined
						}
					: undefined
		}) as LoggingPolicy
	);
	const policy = merged.value;

	if (original?.otlp && hasUnsupportedTarget(original.otlp)) {
		return <UnsupportedInForm supports="OTLP export to a host target" />;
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
			<PolicySection
				icon={<ScrollText size={17} />}
				title={t('Log fields')}
				description={t('Which requests are logged and what each entry contains.')}
			>
				<FieldGroup
					label={t('Stdout preset')}
					tooltip={props.help.field<LoggingPolicy>('LoggingPolicy', 'preset')}
				>
					<EnumSelector
						ariaLabel={t('Stdout preset')}
						value={preset}
						options={[
							{ value: 'default', label: t('Default'), description: t('Human-oriented fields.') },
							{ value: 'otel', label: 'OpenTelemetry' }
						]}
						schema={props.help.fieldNode<LoggingPolicy>('LoggingPolicy', 'preset')}
						onChange={setPreset}
					/>
				</FieldGroup>
				<FieldGroup
					label={t('Filter')}
					tooltip={props.help.field<LoggingPolicy>('LoggingPolicy', 'filter')}
				>
					<MiniMonacoEditor
						className="micro"
						language="cel"
						value={filter}
						onChange={setFilter}
						placeholder={t('response.code >= 400')}
					/>
				</FieldGroup>
				<KeyValueEditor
					label={t('Add fields')}
					tooltip={props.help.field<LoggingPolicy>('LoggingPolicy', 'add')}
					values={add}
					keyPlaceholder="user"
					valuePlaceholder="jwt.sub"
					valueKind="cel"
					onChange={setAdd}
				/>
				<ListEditor
					label={t('Remove fields')}
					tooltip={props.help.field<LoggingPolicy>('LoggingPolicy', 'remove')}
					values={remove}
					placeholder="http.user_agent"
					onChange={setRemove}
				/>
			</PolicySection>
			<PolicySection
				icon={<Send size={17} />}
				title={t('OTLP export')}
				description={t('Send access logs to an OpenTelemetry collector.')}
			>
				<OptionCheckbox
					checked={otlpEnabled}
					onChange={setOtlpEnabled}
					title={t('Export logs over OTLP')}
				/>
				{otlpEnabled ? (
					<>
						<div className="form-grid">
							<Field label={t('Collector host')}>
								<Input
									value={otlpHost}
									onChange={event => setOtlpHost(event.target.value)}
									placeholder={t('localhost:4317')}
								/>
							</Field>
							<FieldGroup
								label={t('Protocol')}
								tooltip={props.help.field<OtlpLoggingConfig>('OtlpLoggingConfig', 'protocol')}
							>
								<EnumSelector
									ariaLabel={t('OTLP protocol')}
									value={otlpProtocol}
									options={otlpProtocolOptions}
									schema={props.help.fieldNode<OtlpLoggingConfig>('OtlpLoggingConfig', 'protocol')}
									onChange={setOtlpProtocol}
								/>
							</FieldGroup>
							{otlpProtocol === 'http' ? (
								<Field
									label={t('Path')}
									tooltip={props.help.field<OtlpLoggingConfig>('OtlpLoggingConfig', 'path')}
								>
									<Input
										value={otlpPath}
										onChange={event => setOtlpPath(event.target.value)}
										placeholder="/v1/logs"
									/>
								</Field>
							) : null}
						</div>
						<FieldGroup
							label={t('OTLP filter')}
							tooltip={props.help.field<OtlpLoggingConfig>('OtlpLoggingConfig', 'filter')}
						>
							<MiniMonacoEditor
								className="micro"
								language="cel"
								value={otlpFilter}
								onChange={setOtlpFilter}
								placeholder="true"
							/>
						</FieldGroup>
					</>
				) : null}
			</PolicySection>
			<PolicySection
				icon={<Database size={17} />}
				title={t('Database')}
				description={t("Logs stored for the UI's Logs and Analytics pages.")}
			>
				<FieldGroup
					label={t('LLM detail')}
					tooltip={props.help.field<LoggingPolicy>('LoggingPolicy', 'database.llm')}
				>
					<EnumSelector
						ariaLabel={t('LLM detail')}
						value={llmMode}
						options={[
							{ value: 'default', label: t('Default') },
							{ value: 'metadata', label: t('Metadata') },
							{ value: 'full', label: t('Full') }
						]}
						schema={props.help.fieldNode<LoggingPolicy>('LoggingPolicy', 'database.llm')}
						onChange={setLlmMode}
					/>
				</FieldGroup>
				<KeyValueEditor
					label={t('Database fields')}
					tooltip={props.help.field<LoggingPolicy>('LoggingPolicy', 'database.add')}
					values={databaseAdd}
					keyPlaceholder="team"
					valuePlaceholder={'request.headers["x-team"]'}
					valueKind="cel"
					onChange={setDatabaseAdd}
				/>
			</PolicySection>
		</form>
	);
}
