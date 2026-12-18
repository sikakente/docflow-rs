#!/usr/bin/env sh
# Creates .env from .env.example with fresh random local passwords.
# Refuses to overwrite an existing .env.
set -eu

if [ -f .env ]; then
  echo ".env already exists; delete it first to regenerate" >&2
  exit 1
fi

pg_password=$(openssl rand -hex 24)
s3_secret=$(openssl rand -hex 24)

sed -e "1,2d" \
  -e "s|^POSTGRES_PASSWORD=.*|POSTGRES_PASSWORD=${pg_password}|" \
  -e "s|\${POSTGRES_PASSWORD}|${pg_password}|" \
  -e "s|^AWS_SECRET_ACCESS_KEY=.*|AWS_SECRET_ACCESS_KEY=${s3_secret}|" \
  -e "s|^MINIO_ROOT_PASSWORD=.*|MINIO_ROOT_PASSWORD=${s3_secret}|" \
  .env.example > .env
chmod 600 .env
echo "Created .env with generated local passwords"
