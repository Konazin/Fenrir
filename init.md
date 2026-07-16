Continue o desenvolvimento do **Fenrir**, daemon Linux em Rust para orquestração segura de memória durante jogos.

# Estado atual

Já existem:

* runtime `observe`, `dry-run` e `active`;
* cgroups v2 delegados;
* telemetria real;
* policy replay e comparação;
* attach convergente;
* rollback idempotente;
* mutation worker único;
* filas bounded;
* journal dedicado com ordering, checksum e recovery;
* perfil multiambiente;
* 7 topologias de cgroup e 14 cenários de telemetria;
* 78 testes comuns e testes delegados;
* nenhuma escrita em controles de memória.

# Objetivo

Implementar, nesta ordem:

1. importação de relatórios reais sanitizados para o corpus;
2. versionamento e retenção segura do journal;
3. suporte experimental e reversível a `memory.low`.

Não implementar:

* `memory.min`;
* `memory.high`;
* `memory.max`;
* freeze;
* kill;
* `drop_caches`;
* tuning global de swap;
* encerramento automático de processos.

# 1. Corpus real sanitizado

Adicionar comandos:

```bash
fenrir environment capture --output report.json
fenrir corpus import report.json
fenrir corpus validate
fenrir corpus list
```

## Capture

Coletar apenas dados necessários:

* kernel e distribuição;
* systemd;
* cgroup namespace;
* mountinfo relevante;
* cgroup atual;
* controllers;
* subtree control;
* capabilities;
* arquivos de memória disponíveis;
* permissões;
* LSM detectado;
* resultado dos doctors.

Sanitizar:

* username;
* hostname;
* home;
* caminhos pessoais;
* comandos;
* PIDs;
* IDs de máquina;
* nomes de processos;
* variáveis de ambiente.

Não coletar arquivos completos de `/proc` sem filtragem.

## Import

Converter relatório sanitizado em fixture reproduzível.

Requisitos:

* validar schema;
* rejeitar versão desconhecida;
* impedir path traversal;
* gerar identificador determinístico;
* detectar duplicatas;
* não sobrescrever fixture existente silenciosamente;
* produzir manifesto com resultado esperado.

Versionar formatos:

```text
FENRIR_ENVIRONMENT_REPORT_V1
FENRIR_CORPUS_V1
FENRIR_JOURNAL_V1
```

Adicionar golden tests.

# 2. Retenção e compactação do journal

O journal append-only não pode crescer indefinidamente.

Configuração:

```toml
[journal.retention]
enabled = true
max_file_size_mb = 16
max_checkpoints = 2048
compact_after_checkpoints = 512
keep_recent_checkpoints = 64
```

A compactação deve preservar:

* último snapshot integral;
* valor original de controles;
* ações aplicadas;
* processos movidos;
* memberships anteriores;
* estado do rollback;
* erros relevantes;
* sequência monotônica;
* checksum;
* informação suficiente para recovery.

Fluxo:

```text
read valid records
build compact snapshot
write temporary file
sync temporary file
atomic rename
sync directory
verify new journal
```

Requisitos:

* compactação fora da thread Tokio;
* um único writer;
* não compactar durante mutação crítica;
* checkpoint crítico tem prioridade;
* crash durante compactação não pode destruir o journal anterior;
* arquivo corrompido deve ser preservado;
* recovery deve aceitar o último checkpoint válido;
* não descartar evidência necessária para rollback.

Adicionar fault injection para:

* disco cheio;
* rename falhando;
* sync falhando;
* crash antes e depois do rename;
* checksum inválido;
* sequência regressiva;
* arquivo temporário abandonado.

# 3. memory.low experimental

Implementar apenas `memory.low`.

O recurso deve ser:

* desativado por padrão;
* simulado por padrão;
* opt-in;
* aplicado apenas em ambiente `Full`;
* registrado no journal;
* verificado após escrita;
* restaurado no rollback.

Configuração:

```toml
[memory_protection]
enabled = false
mode = "simulate"
apply_on_state = "Critical"
restore_on_recovery = true
restore_on_exit = true

minimum_low_mb = 256
maximum_low_mb = 4096
max_percent_of_total_ram = 50

system_reserve_mb = 1536
desktop_reserve_mb = 768
safety_margin_mb = 512

adjustment_step_mb = 256
minimum_adjustment_interval_seconds = 10
recovery_stability_seconds = 20

[memory_protection.experimental]
allow_memory_low_write = false
```

Modos:

* `disabled`;
* `simulate`;
* `active`.

Modo ativo exige simultaneamente:

* perfil `Full`;
* runtime ativo;
* `enabled = true`;
* `mode = "active"`;
* `allow_memory_low_write = true`;
* telemetria essencial saudável;
* cgroup da sessão validado.

Falhar fechado.

# Plano de proteção

Criar:

```rust
pub struct MemoryProtectionPlan {
    pub current_low_bytes: u64,
    pub original_low_bytes: u64,
    pub suggested_low_bytes: u64,
    pub maximum_allowed_bytes: u64,
    pub game_current_bytes: u64,
    pub system_reserve_bytes: u64,
    pub desktop_reserve_bytes: u64,
    pub safety_margin_bytes: u64,
    pub applicable: bool,
    pub reason: String,
    pub warnings: Vec<String>,
}
```

O cálculo deve considerar:

* RAM total;
* `MemAvailable`;
* swap;
* `memory.current`;
* memória fora do cgroup;
* PSI global e do cgroup;
* taxa de crescimento;
* major faults;
* iGPU;
* estado da policy;
* reservas configuradas.

Regras:

* nunca consumir reservas do sistema;
* nunca ultrapassar limites configurados;
* não aumentar proteção com telemetria degradada;
* não reagir a um único sinal isolado;
* aplicar hysteresis e rate limit;
* evitar oscilações;
* em `Emergency`, não aumentar cegamente a proteção do jogo;
* se o budget for insuficiente, recusar.

# Aplicação segura

Toda alteração deve seguir:

```text
plan
checkpoint crítico
revalidate
write
verify
checkpoint crítico
```

Antes da escrita:

1. validar lifecycle `Running`;
2. validar ambiente `Full`;
3. validar session lock;
4. reler `memory.low`;
5. salvar valor original;
6. recalcular budget;
7. confirmar que shutdown não começou.

Depois:

1. reler `memory.low`;
2. confirmar valor;
3. atualizar journal;
4. publicar resultado;
5. registrar telemetria.

Somente o mutation worker pode escrever.

# Policy

Adicionar:

```rust
pub enum MemoryProtectionRecommendation {
    NoChange,
    IncreaseLow { target_bytes: u64 },
    DecreaseLow { target_bytes: u64 },
    RestoreOriginal,
    Refuse { reason: String },
}
```

Comportamento:

* `Normal`: manter ou restaurar;
* `Elevated`: monitorar;
* `Critical`: recomendar aumento limitado;
* `Emergency`: priorizar sobrevivência do sistema;
* `Recovering`: reduzir gradualmente ou restaurar.

Modo `simulate` deve produzir exatamente os planos que o modo ativo tentaria aplicar, sem escrever.

# CLI

Adicionar:

```bash
fenrir memory inspect --pid <PID>
fenrir memory plan --pid <PID>
fenrir memory apply --session <ID>
fenrir memory restore --session <ID>
fenrir memory watch --session <ID>
```

`apply` deve exigir todos os opt-ins e imprimir o plano antes da escrita.

`restore` deve usar o valor original persistido no journal.

# Rollback e recovery

Em término normal, SIGINT, SIGTERM, falha ou recovery:

* restaurar `memory.low` original;
* verificar restauração;
* persistir resultado;
* manter journal em falha;
* classificar rollback como completo ou parcial.

Recovery deve tratar:

* crash antes da escrita;
* crash após escrita;
* crash antes do checkpoint posterior;
* valor alterado externamente;
* cgroup removido;
* sessão já restaurada.

Nunca sobrescrever mudança externa sem comprovar que o valor atual foi aplicado pelo Fenrir.

# Testes obrigatórios

Adicionar testes para:

## Corpus real

* captura sanitizada;
* remoção de dados pessoais;
* import válido;
* versão futura recusada;
* duplicata;
* path traversal;
* golden tests.

## Journal

* compactação normal;
* retenção;
* crash durante compactação;
* arquivo truncado;
* checksum inválido;
* sequência regressiva;
* recovery após compactação;
* checkpoint crítico durante pedido de compactação.

## memory.low

* modo simulate sem escrita;
* perfil não Full;
* telemetria incompleta;
* budget insuficiente;
* iGPU;
* hysteresis;
* rate limit;
* escrita e verificação;
* escrita divergente;
* shutdown durante aplicação;
* rollback;
* rollback repetido;
* valor alterado externamente;
* crash antes e depois da escrita.

Adicionar teste real delegado com processo descartável.

O teste deve:

1. criar cgroup;
2. registrar `memory.low` original;
3. aplicar valor pequeno e seguro;
4. verificar;
5. restaurar;
6. verificar restauração;
7. remover cgroup;
8. confirmar journal final.

Nunca usar o shell atual.

# Critérios de aceite

O marco termina quando:

1. relatórios reais puderem ser capturados e importados com sanitização;
2. formatos estiverem versionados;
3. corpus validar fixtures sintéticas e reais;
4. journal possuir retenção e compactação segura;
5. recovery continuar funcional após compactação;
6. `memory.low` puder ser planejado em simulate;
7. modo ativo exigir todos os opt-ins;
8. escrita usar checkpoint e verificação;
9. rollback restaurar o valor original;
10. teste delegado real passar;
11. nenhuma outra política de memória for implementada.

# Validação

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
git diff --check
```

Executar:

```bash
fenrir environment capture --output /tmp/fenrir-report.json
fenrir corpus import /tmp/fenrir-report.json
fenrir corpus validate

fenrir memory inspect --pid <PID_DESCARTAVEL>
fenrir memory plan --pid <PID_DESCARTAVEL>

scripts/test-systemd-delegation.sh
scripts/test-memory-low.sh
scripts/test-soak.sh --duration 300
```

# Entrega esperada

Apresente:

1. formatos e versões;
2. sanitização;
3. ambientes reais incorporados;
4. compactação e retenção;
5. garantias de recovery;
6. cálculo do `memory.low`;
7. aplicação e verificação;
8. rollback;
9. teste delegado;
10. soak test;
11. testes e validações;
12. limitações;
13. riscos restantes.

Modifique efetivamente o repositório. Não implemente UI nem outros controles de memória neste marco.
