import type { enCore } from '@/locales/en/core';
import type { LocaleShape } from '@/locales/types';

export const zhCNCore = {
	common: {
		apply: '应用',
		auto: '自动',
		back: '返回',
		cancel: '取消',
		clear: '清除',
		close: '关闭',
		confirm: '确认',
		copied: '已复制',
		copy: '复制',
		create: '创建',
		delete: '删除',
		discardChanges: '放弃更改',
		edit: '编辑',
		enabled: '已启用',
		disabled: '已禁用',
		loading: '加载中…',
		noMatches: '无匹配项',
		noOptions: '无可选项',
		noMatchesCustomValues: '无匹配项，支持输入自定义值。',
		noValuesFound: '未找到值。',
		none: '无',
		notAvailable: '不可用',
		optional: '可选',
		refresh: '刷新',
		remove: '移除',
		required: '必填',
		reset: '重置',
		save: '保存',
		saveFailed: '保存失败',
		saving: '保存中…',
		search: '搜索{{label}}',
		searchPlaceholder: '搜索{{label}}…',
		select: '选择',
		showOptions: '显示{{label}}选项',
		viewDiff: '查看差异'
	},
	language: {
		english: 'English',
		select: '选择语言',
		simplifiedChinese: '简体中文'
	},
	dateRange: {
		apply: '应用',
		cancel: '取消',
		from: '开始时间',
		interval: '时间粒度',
		intervalSummary: '时间粒度：{{duration}} · {{timezone}}',
		invalidDate: '无效日期',
		last1Hour: '最近 1 小时',
		last12Hours: '最近 12 小时',
		last24Hours: '最近 24 小时',
		last7Days: '最近 7 天',
		last14Days: '最近 14 天',
		last30Days: '最近 30 天',
		now: '当前',
		quickRanges: '快捷范围',
		timeRange: '时间范围',
		to: '结束时间',
		second_one: '{{count}} 秒',
		second_other: '{{count}} 秒',
		minute_one: '{{count}} 分钟',
		minute_other: '{{count}} 分钟',
		hour_one: '{{count}} 小时',
		hour_other: '{{count}} 小时',
		day_one: '{{count}} 天',
		day_other: '{{count}} 天'
	},
	drawer: {
		back: '返回',
		discardUnsavedChanges: '放弃未保存的更改？',
		invalidConfiguration: '配置无效',
		raw: '原始 YAML',
		rawModeUnavailable: '原始模式不可用',
		rawModeUnavailableBody: '表单中仍有无效项，请修复后再切换为原始 YAML 编辑。',
		unsavedChangesMessage: '当前更改尚未保存，关闭后将丢失。'
	},
	schema: {
		array: '数组',
		help: '帮助',
		object: '对象',
		oneOf: '以下选项之一：',
		required: '必填',
		value: '值'
	},
	shell: {
		accountLabel: '账户：{{label}}',
		accountMenu: '账户信息',
		brandHome: 'agentgateway 首页',
		breadcrumb: '面包屑导航',
		clientSetup: '客户端配置',
		configReloadFailed: '配置重载失败',
		configReloadFailedBody:
			'上次配置重载被拒绝，网关仍在运行先前的配置。请修复配置并重新保存以重试。',
		documentation: '文档',
		feedback: '反馈',
		gatewayOverview: '网关概览',
		llmConfiguration: 'LLM 配置',
		loadingRawConfiguration: '正在加载原始配置…',
		mcpConfiguration: 'MCP 配置',
		policyTools: '策略工具',
		primaryNavigation: '主导航',
		projectLinks: '项目链接',
		readOnlyMode: '只读模式',
		readOnlyModeBody: '当前 UI 处于只读模式，已禁用编辑操作。',
		signedIn: '已登录',
		signedInAs: '当前登录账户',
		signOut: '退出登录',
		toggleTheme: '切换主题',
		trafficConfiguration: '流量配置'
	},
	nav: {
		analytics: '分析',
		celPlayground: 'CEL 调试台',
		chatPlayground: '对话调试台',
		clientSetup: '客户端配置',
		costs: '成本',
		gateway: '网关',
		gateways: '网关',
		getStarted: '快速开始',
		guardrails: '安全护栏',
		home: '首页',
		keys: '虚拟 API 密钥',
		listeners: '监听器',
		llm: 'LLM',
		logs: '日志',
		mcp: 'MCP',
		models: '模型',
		observability: '可观测性',
		policies: '策略',
		providers: '模型提供商',
		rawConfiguration: '原始配置',
		routes: '路由',
		servers: '服务器',
		settings: '设置',
		toolPlayground: '工具调试台',
		tools: '工具',
		traffic: '流量',
		ui: 'UI'
	},
	errors: {
		yamlRoundTripMismatch: '修改后的 YAML 重新解析后，与请求中的配置值不一致。',
		staleWriteConflict: '编辑期间服务端配置已发生变更，请刷新并确认后再保存。'
	},
	components: {
		configDiff: {
			hybridFileWriteMessage: '混合模式下文件配置为只读。请复制此差异并直接更新配置文件。',
			hybridFileWriteOverrideMessage: '覆盖写入已激活。点击将此更改写入配置文件。',
			noDiff: '无差异'
		},
		copy: {
			copyFailed: '复制失败',
			copyKey: '复制密钥',
			copyToClipboard: '复制到剪贴板'
		},
		gatewayBinding: {
			allListeners: '{{name}}（所有监听器）',
			automatic: '自动',
			automaticDescription: '默认网关支持 HTTP 时使用该网关，否则监听端口 {{port}}。',
			dedicatedPort: '专用端口',
			dedicatedPortDescription: '将此服务面绑定到独立监听端口。',
			listenerCount_one: '{{count}} 个监听器',
			listenerCount_other: '{{count}} 个监听器',
			port: '端口',
			portNumber: '端口 {{port}}'
		},
		multiCheckbox: {
			noMatchingValues: '没有匹配的值。'
		},
		catalogModel: {
			loading: '正在加载模型目录…',
			noMatches: '目录中无匹配项，支持输入自定义模型名称。',
			placeholder: '选择或输入模型'
		},
		wildcardModel: {
			placeholder: '模型名称'
		},
		modelOptions: {
			virtualModel: '虚拟模型'
		}
	},
	api: {
		authenticationRequired: '需要身份认证。请登录后刷新页面。',
		couldNotReach: '无法连接到 {{url}}：{{message}}',
		logStreamFailed: '日志流失败',
		mcpGatewayStatus: 'MCP 网关从 {{url}} 返回了 {{status}} {{statusText}}',
		requestFailed: '请求失败'
	},
	hooks: {
		configCouldNotBeRead: '无法读取网关配置。',
		hybridFileReadOnly: '混合模式下文件配置为只读。请复制差异并直接更新配置文件。',
		staleResourceWrite:
			'此资源在您打开后已发生变更。请重新打开以加载最新版本，再重新应用您的更改。',
		uiReadOnly: '当前 UI 配置为只读模式。'
	},
	validation: {
		configValidationFailed: '配置校验失败：{{errors}}',
		invalidConfigValue: '配置值无效。',
		invalidValue: '无效值',
		invalidValueLower: '无效值',
		invalidYaml: '无效的 YAML',
		invalidYamlSentence: '无效的 YAML。',
		unknownField: '未知字段',
		yamlMustBeObject: '配置必须是 YAML 对象。'
	},
	config: {
		customProvider: '自定义',
		warnings: {
			azureResourceNameRecommended: 'Azure 模型应设置资源名称。',
			bedrockRegionRecommended: 'Bedrock 模型应设置 AWS 区域。',
			duplicateMcpServers: '存在重复的 MCP 服务器名称：{{names}}。',
			duplicateModelIds: '存在重复的模型 ID：{{ids}}。',
			duplicateModelNames:
				'存在重复的模型名称：{{names}}。当多个匹配条目都允许请求时，将按列表顺序优先匹配。请在配置中为每个条目添加唯一的 id 以消除此警告。',
			modelNameRequired: '请填写模型名称。',
			modelWarningEntry: '{{model}}：{{warning}}',
			providerReferenceRequired: '请选择提供商引用。',
			providerRequired: '请选择模型提供商。',
			referencedModelUpstreamOnly: '引用提供商的模型只能设置上游模型。',
			unnamedModel: '未命名模型',
			vertexProjectRecommended: 'Vertex 模型应设置项目。',
			virtualApiKeyMode: '虚拟 API 密钥模式为 {{mode}}，可能会接受未经身份认证的请求。'
		}
	},
	home: {
		configApiUnavailable: '配置 API 不可用',
		configureUiPolicies: '配置 UI 策略',
		counts: {
			bind_one: '{{count}} 个端口绑定',
			bind_other: '{{count}} 个端口绑定',
			configuredServer_one: '{{count}} 个已配置服务器',
			configuredServer_other: '{{count}} 个已配置服务器',
			gateway_one: '{{count}} 个网关',
			gateway_other: '{{count}} 个网关',
			listener_one: '{{count}} 个监听器',
			listener_other: '{{count}} 个监听器',
			model_one: '{{count}} 个模型',
			model_other: '{{count}} 个模型',
			route_one: '{{count}} 条路由',
			route_other: '{{count}} 条路由',
			sharedProvider_one: '{{count}} 个共享提供商',
			sharedProvider_other: '{{count}} 个共享提供商',
			virtualModel_one: '{{count}} 个虚拟模型',
			virtualModel_other: '{{count}} 个虚拟模型'
		},
		docs: '文档',
		endpointGateway: '网关 {{gateways}}',
		gatewaySurfaces: '网关服务面',
		loadingConfig: '正在加载网关配置',
		startup: {
			continue: '继续',
			intro: '选择此网关需要提供的服务。跳过的项目可随时在之后启用。',
			llmDescription: '模型、模型提供商与 API 密钥。',
			mcpDescription: 'MCP 服务器与工具。',
			skipSetup: '跳过设置',
			trafficDescription: 'HTTP 与 TCP 路由及后端。',
			welcome: '欢迎使用 Agentgateway'
		},
		surfaces: {
			llmEnable: '启用 LLM',
			llmEnabled: '已启用 LLM',
			llmSetupLabel: '配置模型',
			llmSetupText: '请先添加模型，再提供 LLM 流量服务。',
			mcpEnable: '启用 MCP',
			mcpEnabled: '已启用 MCP',
			mcpSetupLabel: '配置服务器',
			mcpSetupText: '请先添加 MCP 目标，工具才会可用。',
			trafficEnable: '启用流量',
			trafficEnabled: '已启用流量',
			trafficGatewaysSetupLabel: '配置网关',
			trafficGatewaysSetupText: '请先添加网关，再提供 HTTP 流量服务。',
			trafficListenersSetupLabel: '配置监听器',
			trafficListenersSetupText: '请先添加监听器，再提供 HTTP 或 TCP 流量服务。'
		},
		title: '网关概览',
		uiExposedBody: '未经身份认证的用户可以直接访问 UI；建议添加身份认证或权限控制策略以保护 UI。',
		uiExposedTitle: 'UI 未配置身份认证即对外暴露',
		warningCount_one: '{{count}} 条警告',
		warningCount_other: '{{count}} 条警告'
	},
	getStarted: {
		advanced: '高级选项',
		automaticGateway: '自动（{{gateways}}）',
		backToHome: '返回首页',
		createDefaultGateway: '创建默认网关。',
		enable: '启用',
		llm: {
			continue: '继续前往模型',
			description: '将 LLM 设置添加到配置中，然后配置模型。',
			title: '启用 LLM'
		},
		mcp: {
			continue: '继续前往服务器',
			description: '将 MCP 设置添加到配置中，然后连接服务器。',
			title: '启用 MCP'
		},
		opening: '正在打开{{destination}}',
		traffic: {
			continue: '继续前往网关',
			description: '将流量设置添加到配置中，然后配置网关和路由。',
			title: '启用流量'
		},
		useConfiguredGateway: '使用已配置的网关。'
	},
	login: {
		description: '请使用您所在组织的身份提供商登录以继续。',
		heading: '登录',
		pageTitle: '登录 · Agentgateway',
		signInWithSso: '使用 SSO 登录'
	},
	editorContracts: {
		unsupportedInForm: '表单编辑器仅支持{{supports}}，因此当前项以原始 YAML 方式编辑。',
		lostFieldsTitle: '此表单无法显示该配置的全部内容',
		lostFieldsBody: '保存将会覆盖{{fields}}。如需保留，请点击代码图标以原始 YAML 方式编辑。',
		lostFieldsParts: '部分配置'
	}
} as const satisfies LocaleShape<typeof enCore>;
