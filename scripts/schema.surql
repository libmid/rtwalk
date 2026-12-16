OPTION IMPORT;
DEFINE TABLE user SCHEMALESS;
DEFINE TABLE user_secret SCHEMALESS;
DEFINE TABLE post SCHEMALESS;
DEFINE TABLE forum SCHEMALESS;
DEFINE TABLE comment SCHEMALESS;

DEFINE ANALYZER english_analyzer TOKENIZERS blank FILTERS lowercase, snowball(english);

DEFINE INDEX user_username_index ON user FIELDS username SEARCH ANALYZER english_analyzer BM25;
DEFINE INDEX user_display_name_index ON user FIELDS display_name SEARCH ANALYZER english_analyzer BM25;
DEFINE INDEX user_bio_index ON user FIELDS bio SEARCH ANALYZER english_analyzer BM25;

DEFINE INDEX forum_name_index ON forum FIELDS name SEARCH ANALYZER english_analyzer BM25;
DEFINE INDEX forum_display_name_index ON forum FIELDS display_name SEARCH ANALYZER english_analyzer BM25;
DEFINE INDEX forum_description_index ON forum FIELDS description SEARCH ANALYZER english_analyzer BM25;

DEFINE INDEX post_title_index ON post FIELDS title SEARCH ANALYZER english_analyzer BM25;
DEFINE INDEX post_content_index ON post FIELDS content SEARCH ANALYZER english_analyzer BM25;

DEFINE INDEX comment_content_index ON comment FIELDS content SEARCH ANALYZER english_analyzer BM25;
