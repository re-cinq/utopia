{{- define "utopia.labels" -}}
app.kubernetes.io/name: utopia
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "utopia.dbSecret" -}}
{{- .Values.database.existingSecret | default (printf "%s-db" .Release.Name) -}}
{{- end -}}
