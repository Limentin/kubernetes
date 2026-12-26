{{- define "limentin.name" -}}
{{- printf "%s-controller" .Release.Name | trunc 50 | trimSuffix "-" -}}
{{- end -}}

{{- define "limentin.image" -}}
{{- printf "%s:%s" .Values.image.repository (.Values.image.tag | default .Chart.AppVersion) -}}
{{- end -}}

{{- define "limentin.selector" -}}
app.kubernetes.io/name: limentin
app.kubernetes.io/component: controller
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "limentin.labels" -}}
{{ include "limentin.selector" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}
