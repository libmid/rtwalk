#!/usr/bin/env bash
set -euo pipefail

DB_URL="${DB_URL:-localhost:8000}"
DB_USER="${DB_USER:-root}"
DB_PASSWORD="${DB_PASSWORD:-root}"
DB_NS="${DB_NS:-dev}"
DB_NAME="${DB_NAME:-rtwalk}"

run_sql() {
  curl -fsS -X POST \
    -u "${DB_USER}:${DB_PASSWORD}" \
    -H "Surreal-NS: ${DB_NS}" \
    -H "Surreal-DB: ${DB_NAME}" \
    -H "Accept: application/json" \
    -d "$1" \
    "http://${DB_URL}/sql"
  echo
}

run_sql "DEFINE ANALYZER english_analyzer TOKENIZERS blank FILTERS lowercase, snowball(english);"

run_sql "DEFINE INDEX user_username_index ON user FIELDS username SEARCH ANALYZER english_analyzer BM25;"
run_sql "DEFINE INDEX user_display_name_index ON user FIELDS display_name SEARCH ANALYZER english_analyzer BM25;"
run_sql "DEFINE INDEX user_bio_index ON user FIELDS bio SEARCH ANALYZER english_analyzer BM25;"

run_sql "DEFINE INDEX forum_name_index ON forum FIELDS name SEARCH ANALYZER english_analyzer BM25;"
run_sql "DEFINE INDEX forum_display_name_index ON forum FIELDS display_name SEARCH ANALYZER english_analyzer BM25;"
run_sql "DEFINE INDEX forum_description_index ON forum FIELDS description SEARCH ANALYZER english_analyzer BM25;"

run_sql "DEFINE INDEX post_title_index ON post FIELDS title SEARCH ANALYZER english_analyzer BM25;"
run_sql "DEFINE INDEX post_content_index ON post FIELDS content SEARCH ANALYZER english_analyzer BM25;"

run_sql "DEFINE INDEX comment_content_index ON comment FIELDS content SEARCH ANALYZER english_analyzer BM25;"
