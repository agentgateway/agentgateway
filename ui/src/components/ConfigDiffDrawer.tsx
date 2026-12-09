import { DiffEditor } from '@monaco-editor/react';
import { Button } from 'antd';
import { FileText, Save } from 'lucide-react';
import { type ReactNode, useContext, useId, useState } from 'react';

import { Drawer, DrawerCheckContext, Tooltip } from '@/components/Primitives';
import { cloneConfig } from '@/config';
import { configureConfigYamlMonaco } from '@/configMonaco';
import { allowNextHybridFileWrite, useHybridFileWriteOverrideKeys, useRuntimeInfo } from '@/hooks';
import { useLocale } from '@/i18n';
import { monacoTheme } from '@/monacoWorkers';
import { toYamlText } from '@/policies/policyUtils';
import { useTheme } from '@/theme';
import type { GatewayConfig } from '@/types';

const hybridFileWriteMessage =
	'File configuration is read-only in hybrid mode. Copy this diff and update the configuration file directly.';
const hybridFileWriteOverrideMessage =
	'Override active. Click to write this change to the configuration file.';

export function ConfigSaveButton(props: {
	children: ReactNode;
	disabled?: boolean;
	allowHybridWrite?: boolean;
	hybridFileWriteMessage?: string;
	onClick: () => void;
}) {
	const runtime = useRuntimeInfo();
	const overrideKeysActive = useHybridFileWriteOverrideKeys();
	const fileWriteDisabled =
		runtime.data?.ui.configStoreMode === 'hybrid' && !props.allowHybridWrite;
	// Blocked saves look disabled without hover colours; the override keys make them clickable.
	const blocked = fileWriteDisabled && !overrideKeysActive;
	const button = (
		<Button
			type="primary"
			style={blocked ? { opacity: 0.6, pointerEvents: 'none' } : undefined}
			disabled={props.disabled}
			aria-disabled={fileWriteDisabled}
			onClick={event => {
				if (fileWriteDisabled) {
					if ((!event.ctrlKey && !event.metaKey) || !event.shiftKey) return;
					allowNextHybridFileWrite();
				}
				props.onClick();
			}}
		>
			{props.children}
		</Button>
	);
	if (!fileWriteDisabled) return button;
	return (
		<Tooltip
			content={
				overrideKeysActive
					? hybridFileWriteOverrideMessage
					: (props.hybridFileWriteMessage ?? hybridFileWriteMessage)
			}
		>
			<span style={{ display: 'inline-flex', cursor: blocked ? 'not-allowed' : undefined }}>
				{button}
			</span>
		</Tooltip>
	);
}

const configTopLevelOrder = [
	'config',
	'binds',
	'frontendPolicies',
	'policies',
	'workloads',
	'services',
	'backends',
	'routeGroups',
	'gateways',
	'routes',
	'llm',
	'mcp',
	'ui'
];

export function ConfigDiffDrawer(props: {
	title: string;
	original: string;
	modified: string;
	saving?: boolean;
	allowHybridWrite?: boolean;
	onClose: () => void;
	onSave?: () => void;
}) {
	const { t } = useLocale();
	const modelId = useId();
	const { theme } = useTheme();
	const modelPath = `inmemory://config-diff/${encodeURIComponent(props.title)}/${encodeURIComponent(modelId)}`;
	const saveButton = props.onSave ? (
		<ConfigSaveButton
			disabled={props.saving}
			allowHybridWrite={props.allowHybridWrite}
			onClick={props.onSave}
		>
			<Save size={16} />
			{t('Save')}
		</ConfigSaveButton>
	) : null;
	return (
		<Drawer
			title={props.title}
			variant="nested"
			onClose={props.onClose}
			footer={
				<div className="button-row">
					<Button onClick={props.onClose}>{t('Close')}</Button>
					{saveButton}
				</div>
			}
		>
			<div className="editor-wrap config-diff-editor">
				<DiffEditor
					beforeMount={configureConfigYamlMonaco}
					language="yaml"
					original={props.original}
					modified={props.modified}
					originalModelPath={`${modelPath}/original.yaml`}
					modifiedModelPath={`${modelPath}/modified.yaml`}
					keepCurrentOriginalModel
					keepCurrentModifiedModel
					theme={monacoTheme(theme)}
					options={{
						automaticLayout: true,
						copyWithSyntaxHighlighting: false,
						fontSize: 13,
						minimap: { enabled: false },
						originalEditable: false,
						readOnly: true,
						renderSideBySide: true,
						hideUnchangedRegions: {
							enabled: true
						},
						overviewRulerLanes: 0,
						scrollbar: {
							vertical: 'hidden',
							verticalScrollbarSize: 0,
							alwaysConsumeMouseWheel: false
						},
						scrollBeyondLastLine: false,
						wordWrap: 'off'
					}}
				/>
			</div>
		</Drawer>
	);
}

export function ConfigDiffSaveActions(props: {
	config?: GatewayConfig | null;
	allowHybridWrite?: boolean;
	resourceDiff?:
		| { original: unknown; modified: unknown }
		| (() => { original: unknown; modified: unknown });
	diffTitle: string;
	saveLabel: string;
	saving?: boolean;
	saveDisabled?: boolean;
	hybridFileWriteMessage?: string;
	diffDisabled?: boolean;
	onCancel?: () => void;
	onSave: () => void;
	beforeDiff?: () => boolean;
	applyDiff?: (config: GatewayConfig) => void;
}) {
	const { t } = useLocale();
	const [diff, setDiff] = useState<{
		original: string;
		modified: string;
	} | null>(null);
	const check = useContext(DrawerCheckContext);
	const canDiff = Boolean(props.resourceDiff || (props.config && props.applyDiff));
	const allowHybridWrite = props.allowHybridWrite ?? Boolean(props.resourceDiff);

	function save() {
		if (check && !check()) return;
		props.onSave();
	}

	function viewDiff() {
		if (!canDiff || props.diffDisabled || props.saveDisabled) return;
		if (check && !check()) return;
		if (props.beforeDiff && !props.beforeDiff()) return;
		if (props.resourceDiff) {
			const resourceDiff =
				typeof props.resourceDiff === 'function' ? props.resourceDiff() : props.resourceDiff;
			setDiff({
				original: toYamlText(resourceDiff.original),
				modified: toYamlText(resourceDiff.modified)
			});
			return;
		}
		if (!props.config || !props.applyDiff) return;
		const modified = cloneConfig(props.config);
		props.applyDiff(modified);
		setDiff(configDiffText(props.config, modified));
	}

	const diffButton = (
		<Button
			icon={<FileText size={16} />}
			disabled={props.saving || !canDiff || props.diffDisabled || props.saveDisabled}
			onClick={viewDiff}
		>
			{t('View diff')}
		</Button>
	);

	return (
		<>
			<div className="button-row">
				{props.onCancel ? <Button onClick={props.onCancel}>{t('Cancel')}</Button> : null}
				{props.diffDisabled ? <Tooltip content={t('No diff')}>{diffButton}</Tooltip> : diffButton}
				<ConfigSaveButton
					disabled={props.saving || props.saveDisabled}
					allowHybridWrite={allowHybridWrite}
					hybridFileWriteMessage={props.hybridFileWriteMessage}
					onClick={save}
				>
					<Save size={16} />
					{props.saveLabel}
				</ConfigSaveButton>
			</div>
			{diff ? (
				<ConfigDiffDrawer
					title={props.diffTitle}
					original={diff.original}
					modified={diff.modified}
					saving={props.saving}
					allowHybridWrite={allowHybridWrite}
					onClose={() => setDiff(null)}
					onSave={() => {
						setDiff(null);
						props.onSave();
					}}
				/>
			) : null}
		</>
	);
}

export function configDiffText(original: GatewayConfig, modified: GatewayConfig) {
	return {
		original: toYamlText(original),
		modified: toYamlText(orderConfigForDiff(original, modified))
	};
}

function orderConfigForDiff(original: GatewayConfig, modified: GatewayConfig) {
	const remaining = new Set(Object.keys(modified));
	const ordered: Record<string, unknown> = {};

	function add(key: string) {
		if (!remaining.has(key)) return;
		ordered[key] = (modified as Record<string, unknown>)[key];
		remaining.delete(key);
	}

	for (const key of Object.keys(original)) {
		add(key);
		if (key === 'binds') {
			add('gateways');
			add('routes');
		}
	}
	for (const key of configTopLevelOrder) add(key);
	for (const key of Object.keys(modified)) add(key);

	return ordered as GatewayConfig;
}
