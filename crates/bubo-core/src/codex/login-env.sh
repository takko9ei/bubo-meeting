set +x
printf '\000BUBO_ENV_V1\000CODEX=%s\000PATH=%s\000' "$(command -v codex)" "$PATH"
for bubo_name in HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY http_proxy https_proxy all_proxy no_proxy SSL_CERT_FILE SSL_CERT_DIR NODE_EXTRA_CA_CERTS CURL_CA_BUNDLE REQUESTS_CA_BUNDLE; do
  eval 'if [ "${'"$bubo_name"'+x}" = x ]; then printf "%s=%s\000" "$bubo_name" "$'"$bubo_name"'"; fi'
done
printf '\000'
