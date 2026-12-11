import { Button, Input } from 'antd';
import { SlidersHorizontal, UserCog, X } from 'lucide-react';
import { useState } from 'react';

import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { AwsAssumeRole } from '@/gateway-config';
import {
	type AssumeRoleDraft,
	assumeRoleDraftFrom,
	assumeRoleDraftToValue,
	emptyAssumeRoleDraft,
	roleArnPattern,
	type SessionNameMode
} from '@/policies/backendAuth/awsAssumeRole';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { AdvancedSettingPanel, AdvancedSettingRow } from '@/policies/PolicyLayout';
import type { SchemaHelp } from '@/schemaHelp';

export function AssumeRoleSetting(props: {
	value?: AwsAssumeRole | null;
	help: SchemaHelp;
	onChange: (value: AwsAssumeRole | null) => void;
}) {
	// Starts open when a role is configured, so an existing role is never hidden.
	const [draft, setDraft] = useState<AssumeRoleDraft | null>(() =>
		props.value ? assumeRoleDraftFrom(props.value) : null
	);

	function update(next: AssumeRoleDraft | null) {
		setDraft(next);
		props.onChange(next ? assumeRoleDraftToValue(next) : null);
	}

	if (!draft) {
		return (
			<AdvancedSettingRow
				icon={<UserCog size={17} />}
				title="Assume another IAM role"
				description="Optional. Off: requests are signed with the ambient credentials."
				action={
					<Button
						className="compact-action"
						icon={<SlidersHorizontal size={15} />}
						onClick={() => setDraft(emptyAssumeRoleDraft())}
					>
						Add role
					</Button>
				}
			/>
		);
	}

	const patch = (next: Partial<AssumeRoleDraft>) => update({ ...draft, ...next });
	const roleArn = draft.roleArn.trim();
	const duplicateTags = Object.keys(draft.staticTags).filter(key => key in draft.celTags);

	return (
		<AdvancedSettingPanel
			icon={<UserCog size={17} />}
			title="Assume another IAM role"
			description="Uses the ambient credentials to assume this role, then signs requests as it."
			action={
				<Button icon={<X size={15} />} onClick={() => update(null)}>
					Remove
				</Button>
			}
		>
			<div className="assume-role-fields">
				<div className="form-grid">
					<Field
						label="Role ARN"
						tooltip={props.help.field<AwsAssumeRole>('AwsAssumeRole', 'roleArn')}
						missing={!roleArn}
						hint={
							roleArn && !roleArnPattern.test(roleArn)
								? 'Expected arn:aws:iam::<account-id>:role/<name>.'
								: undefined
						}
					>
						<Input
							value={draft.roleArn}
							onChange={event => patch({ roleArn: event.target.value })}
							placeholder="arn:aws:iam::123456789012:role/bedrock"
						/>
					</Field>
					<Field
						label="External ID"
						tooltip={props.help.field<AwsAssumeRole>('AwsAssumeRole', 'externalId')}
					>
						<Input
							value={draft.externalId}
							onChange={event => patch({ externalId: event.target.value })}
							placeholder="Optional"
						/>
					</Field>
				</div>
				<FieldGroup
					label="Session name"
					tooltip={props.help.field<AwsAssumeRole>('AwsAssumeRole', 'sessionName')}
				>
					<div className="credential-row">
						<SegmentedControl<SessionNameMode>
							ariaLabel="Session name"
							value={draft.sessionMode}
							options={[
								{ value: 'auto', label: 'AWS generated' },
								{ value: 'fixed', label: 'Static' },
								{ value: 'cel', label: 'CEL expression' }
							]}
							onChange={sessionMode => patch({ sessionMode, sessionName: '' })}
						/>
						{draft.sessionMode === 'cel' ? (
							<MiniMonacoEditor
								className="micro"
								language="cel"
								value={draft.sessionName}
								onChange={sessionName => patch({ sessionName })}
								placeholder="jwt.sub"
							/>
						) : draft.sessionMode === 'fixed' ? (
							<Input
								aria-label="Session name"
								value={draft.sessionName}
								onChange={event => patch({ sessionName: event.target.value })}
								placeholder="agentgateway"
							/>
						) : null}
					</div>
				</FieldGroup>
				<KeyValueEditor
					label="Static tags"
					tooltip={props.help.field<AwsAssumeRole>('AwsAssumeRole', 'tags')}
					values={draft.staticTags}
					keyPlaceholder="tag key"
					onChange={staticTags => patch({ staticTags })}
				/>
				<KeyValueEditor
					label="Per-request tags"
					tooltip="Tag values computed per request from a CEL expression."
					values={draft.celTags}
					keyPlaceholder="tag key"
					valueKind="cel"
					valuePlaceholder="jwt.sub"
					onChange={celTags => patch({ celTags })}
				/>
				{duplicateTags.length ? (
					<small>
						Tag keys set in both lists: {duplicateTags.join(', ')}. Keep each key in one list.
					</small>
				) : null}
			</div>
		</AdvancedSettingPanel>
	);
}
