import { DiffEditor } from '@monaco-editor/react';

import { EditorLoading } from '@/components/EditorLoading';
import { configureConfigYamlMonaco } from '@/configMonaco';
import { monacoTheme } from '@/monacoWorkers';
import { useTheme } from '@/theme';

export function ConfigDiffMonaco(props: { modelPath: string; original: string; modified: string }) {
	const { theme } = useTheme();
	return (
		<DiffEditor
			beforeMount={configureConfigYamlMonaco}
			language="yaml"
			loading={<EditorLoading />}
			original={props.original}
			modified={props.modified}
			originalModelPath={`${props.modelPath}/original.yaml`}
			modifiedModelPath={`${props.modelPath}/modified.yaml`}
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
				// Unified view: the drawer is too narrow for two readable columns.
				renderSideBySide: false,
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
	);
}
