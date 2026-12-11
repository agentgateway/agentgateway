import { Button, Input, type InputProps } from 'antd';
import { Eye, EyeOff } from 'lucide-react';
import { useState } from 'react';

// A secret text field masked with CSS, so browsers and password managers never offer to save it.
export function SecretInput(props: Omit<InputProps, 'type' | 'suffix'>) {
	const [visible, setVisible] = useState(false);
	return (
		<Input
			{...props}
			type="text"
			classNames={{ ...props.classNames, input: visible ? undefined : 'masked-secret-input' }}
			autoComplete="off"
			autoCorrect="off"
			autoCapitalize="none"
			spellCheck={false}
			data-1p-ignore="true"
			data-lpignore="true"
			data-form-type="other"
			suffix={
				<Button
					type="text"
					size="small"
					aria-label={visible ? 'Hide secret' : 'Show secret'}
					icon={visible ? <EyeOff size={16} /> : <Eye size={16} />}
					onClick={() => setVisible(current => !current)}
				/>
			}
		/>
	);
}
