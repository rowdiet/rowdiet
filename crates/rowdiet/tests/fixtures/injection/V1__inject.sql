CREATE TABLE "evil
::error file=README.md,line=1::INJECTED-TABLE" (a boolean NOT NULL, b bigint NOT NULL, "c
::stop-commands::tok1
" boolean NOT NULL, d bigint NOT NULL);
CREATE TABLE "evil::warning::INJECTED-CR" (a boolean NOT NULL, b bigint NOT NULL, "c
::stop-commands::tok1
" boolean NOT NULL, d bigint NOT NULL);
CREATE TABLE "evil%0A::error::INJECTED-PCT" (a boolean NOT NULL, b bigint NOT NULL, "c
::stop-commands::tok1
" boolean NOT NULL, d bigint NOT NULL);
CREATE TABLE "evil
::add-mask::secret" (a boolean NOT NULL, b bigint NOT NULL, "c
::stop-commands::tok1
" boolean NOT NULL, d bigint NOT NULL);
CREATE TABLE notes1 (a "evil
::error::TYPE-NOTE" NOT NULL, b bigint NOT NULL);
