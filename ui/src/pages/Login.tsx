import { Button } from 'antd';
import { useEffect } from 'react';

import { apiBase } from '@/api/base';
import logoDark from '@/assets/agw-dark.svg';
import logoLight from '@/assets/agw-light.svg';
import { tr } from '@/i18n';
import { withBasePath } from '@/uiBase';

export function LoginPage() {
	const returnTo = withBasePath(
		new URLSearchParams(window.location.search).get('returnTo') || '/ui',
		apiBase
	);
	const query = new URLSearchParams({ returnTo });
	const pageTitle = tr('login.pageTitle');

	useEffect(() => {
		document.title = pageTitle;
		document.documentElement.dataset.theme =
			localStorage.getItem('theme') ??
			(window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
	}, [pageTitle]);

	return (
		<main className="login-page">
			<section className="login-card" aria-labelledby="login-heading">
				<div className="login-brand">
					<img className="brand-logo brand-logo-light" src={logoLight} alt="agentgateway" />
					<img className="brand-logo brand-logo-dark" src={logoDark} alt="agentgateway" />
				</div>
				<h1 id="login-heading">{tr('login.heading')}</h1>
				<p>{tr('login.description')}</p>
				<Button type="primary" size="large" block href={`${apiBase}/api/auth/login?${query}`}>
					{tr('login.signInWithSso')}
				</Button>
			</section>
		</main>
	);
}
