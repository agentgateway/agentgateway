import { Dropdown as AntDropdown, Button, Input } from 'antd';
import { ChevronDown } from 'lucide-react';
import type { ReactNode } from 'react';

import { FreeformCombobox } from '@/components/FreeformCombobox';
import { SecretInput } from '@/components/SecretInput';

// One place a value can come from, such as the value itself, an environment variable, or a file.
export type SourceOption<S extends string> = {
	value: S;
	// Shown on the menu button.
	label: string;
	// Shown in the menu.
	description: string;
	icon: ReactNode;
	placeholder?: string;
	// The value is a secret, shown masked.
	secret?: boolean;
	// The source takes no value; the input is read-only and shows the placeholder.
	empty?: boolean;
};

// The menu button that picks a source, for placing beside an editor that cannot hold it inside.
export function SourceMenu<S extends string>(props: {
	ariaLabel: string;
	value: S;
	options: SourceOption<S>[];
	onChange: (next: S) => void;
}) {
	const current = props.options.find(option => option.value === props.value) ?? props.options[0];
	return (
		<AntDropdown
			trigger={['click']}
			menu={{
				selectable: true,
				selectedKeys: [props.value],
				items: props.options.map(option => ({
					key: option.value,
					icon: option.icon,
					label: option.description
				})),
				onClick: ({ key }) => {
					if (key !== props.value) props.onChange(key as S);
				}
			}}
		>
			<Button
				type="text"
				size="small"
				className="source-menu-button"
				aria-label={`${props.ariaLabel}: ${current.label}`}
			>
				{current.icon}
				{current.label}
				<ChevronDown size={12} />
			</Button>
		</AntDropdown>
	);
}

// A text input whose source is picked from a menu inside it.
export function SourcedInput<S extends string>(props: {
	ariaLabel: string;
	source: S;
	suggestions?: string[];
	options: SourceOption<S>[];
	value: string;
	onSourceChange: (next: S) => void;
	onChange: (value: string) => void;
}) {
	const option = props.options.find(o => o.value === props.source) ?? props.options[0];
	const prefix = (
		<SourceMenu
			ariaLabel={`${props.ariaLabel} source`}
			value={props.source}
			options={props.options}
			onChange={props.onSourceChange}
		/>
	);
	if (props.suggestions?.length) {
		return (
			<FreeformCombobox
				ariaLabel={props.ariaLabel}
				prefix={prefix}
				value={props.value}
				options={props.suggestions}
				placeholder={option.placeholder}
				onChange={props.onChange}
			/>
		);
	}
	const inputProps = {
		'aria-label': props.ariaLabel,
		prefix,
		placeholder: option.placeholder,
		value: option.empty ? '' : props.value,
		onChange: (event: React.ChangeEvent<HTMLInputElement>) => props.onChange(event.target.value)
	};
	if (option.secret) return <SecretInput {...inputProps} />;
	return (
		<Input
			{...inputProps}
			readOnly={option.empty}
			autoComplete="off"
			spellCheck={false}
			data-1p-ignore="true"
			data-lpignore="true"
			data-form-type="other"
		/>
	);
}
