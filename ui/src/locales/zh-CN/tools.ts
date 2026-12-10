import type { enTools } from '@/locales/en/tools';
import type { LocaleShape } from '@/locales/types';

export const zhCNTools = {
	cel: {
		description: '使用示例或自定义请求对策略表达式进行求值。',
		errorTitle: 'CEL 错误',
		evaluate: '求值',
		evaluationFailed: '求值失败',
		expression: '表达式',
		reference: 'CEL 参考文档',
		requestContextYaml: '请求上下文 YAML',
		result: '结果',
		resultDescription: 'CEL 求值返回的 YAML 值。'
	},
	rawConfig: {
		apiUnavailable: '配置 API 不可用',
		database: {
			columns: {
				id: 'ID',
				kind: '类型',
				revision: '修订版本',
				updated: '更新时间',
				value: '值'
			},
			deleteConfirmAction: '删除资源',
			deleteConfirmBody: '确定删除 {{kind}}/{{id}}？此操作无法撤销。',
			deleteConfirmTitle: '删除数据库资源？',
			deleteFailed: '删除失败',
			deleteResource: '删除数据库资源',
			empty: '暂无数据库资源',
			hideJson: '隐藏 JSON',
			loading: '正在加载数据库资源',
			unavailable: '配置数据库不可用',
			viewJson: '查看 JSON'
		},
		databaseDescription: '查看存储在数据库中的配置资源。',
		detectingMode: '正在检测配置模式',
		diffTitle: '原始配置差异',
		download: '下载',
		fileDescription: '编辑完整的网关 YAML 配置。',
		invalidYaml: '配置 YAML 无效。',
		loadingEditor: '正在加载编辑器…',
		mustBeYamlObject: '配置必须是有效的 YAML 对象。',
		saved: '配置已保存',
		tabs: {
			database: '数据库',
			file: '文件'
		}
	},
	settings: {
		observability: {
			description: '为所有流量配置链路追踪和访问日志。',
			frontendPoliciesSection: '前端策略',
			yamlDescription: '前端策略的只读视图。'
		},
		ui: {
			accessPoliciesSection: 'UI 访问策略',
			addTrafficGatewayHint: '添加流量网关后，即可在管理界面之外提供 UI 访问。',
			configUnavailable: '配置不可用',
			confirmAdminOnly:
				'UI 将仅可通过管理界面访问。管理界面默认监听 localhost，在容器环境中可能无法直接访问。',
			confirmChangeTitle: '更改 UI 网关？',
			confirmNewGateway: 'UI 将改为通过 {{gateway}} 提供访问。',
			confirmRemovedFromGateway:
				'UI 将不再通过 {{gateway}} 提供访问。如果您当前正通过该网关访问 UI，保存后将无法继续访问此页面。',
			description: '将 UI 暴露在流量网关上，并配置用于保护 UI 的策略。',
			diffTitle: 'UI 网关配置差异',
			gatewayAllListeners: '{{name}}（所有监听器）',
			gatewayPort: '端口 {{port}}',
			gatewaysForbidden: '网关已隐藏：您没有查看流量网关列表的权限。',
			policiesDisabledReason: '配置 UI 策略前，需先将 UI 暴露在网关上。',
			publicGateway: '公开网关',
			publicGatewayAriaLabel: '公开 UI 网关',
			publicGatewayDescription: '除管理界面外，同时通过流量网关提供 UI 访问。',
			saveGateway: '保存 UI 网关',
			yamlDescription: 'UI 策略的只读视图，包含混合模式下存储在数据库中的资源。'
		}
	}
} as const satisfies LocaleShape<typeof enTools>;
