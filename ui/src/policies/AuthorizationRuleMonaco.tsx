import Editor from '@monaco-editor/react';

import { celEditorOptions, celLanguage, configureCelMonaco } from '@/celMonaco';
import { EditorLoading } from '@/components/EditorLoading';
import { monacoTheme } from '@/monacoWorkers';
import { useTheme } from '@/theme';

export function AuthorizationRuleMonaco(props: {
	value: string;
	onChange: (value: string) => void;
	focusedOnRequest: Element | null;
}) {
	const { theme } = useTheme();
	return (
		<Editor
			beforeMount={configureCelMonaco}
			language={celLanguage}
			loading={<EditorLoading />}
			theme={monacoTheme(theme)}
			value={props.value}
			onChange={value => props.onChange(value ?? '')}
			onMount={editor => {
				// Skip auto-focus if the user moved to another control while the editor loaded.
				const active = document.activeElement;
				const container = editor.getContainerDomNode();
				if (
					!active ||
					active === props.focusedOnRequest ||
					active.contains(container) ||
					container.contains(active)
				) {
					editor.focus();
				}
			}}
			options={{
				...celEditorOptions,
				lineNumbers: 'off',
				wordWrap: 'on'
			}}
		/>
	);
}
