Continue o desenvolvimento do **Fenrir**, com foco em baixo consumo, operação em segundo plano e validação em máquinas limitadas.

# Estado atual

Já existem:

* daemon leve, cerca de 8 MiB RSS;
* UI Tauri 2 + Vue;
* serviço systemd de usuário;
* presets Safe, Balanced e Experimental;
* telemetria, relatórios e recovery;
* `memory.low` experimental;
* pacote `.deb`;
* UI usando aproximadamente 164 MiB RSS quando aberta;
* fluxo game-ready funcional.

Não implementar novos controles de memória neste marco.

# Objetivos

1. transformar a UI em aplicativo residente na bandeja do sistema;
2. reduzir consumo quando a janela estiver fechada ou minimizada;
3. manter toda a lógica no daemon;
4. criar perfil inicial para **Sober/Roblox**;
5. preparar testes em VMs com 2, 4 e 8 GiB de RAM e 2 ou 4 CPUs.

# 1. Bandeja do sistema

Implementar system tray/AppIndicator no Tauri.

Comportamento padrão:

* fechar a janela esconde a UI;
* daemon continua executando;
* ícone permanece na bandeja;
* clicar no ícone reabre a janela;
* não encerrar a sessão ao fechar a janela.

Menu da bandeja:

```text
Abrir Fenrir
Estado: Normal / Elevated / Critical / Emergency
Sessão: nenhuma / nome do jogo
Modo: Safe / Balanced / Experimental
Ocultar interface
Parar sessão
Restaurar memory.low
Sair completamente
```

`Sair completamente` deve:

* pedir confirmação se houver sessão ativa;
* solicitar finalização e rollback ao daemon;
* aguardar confirmação;
* encerrar UI;
* não parar o serviço systemd por padrão.

A opção de fechar deve ser configurável:

* minimizar para bandeja;
* sair da UI mantendo daemon;
* perguntar sempre.

# 2. Modo de baixo consumo da UI

Quando a janela estiver oculta:

* desmontar ou pausar gráficos;
* interromper animações;
* limpar histórico visual não essencial;
* reduzir polling;
* parar atualizações de componentes invisíveis;
* manter apenas estado resumido para bandeja;
* não manter uPlot renderizando;
* não acumular eventos no frontend.

Frequências sugeridas:

```text
Janela ativa: 1 segundo
Janela minimizada: 5 segundos
Janela oculta na bandeja: 10 segundos
Sessão Critical/Emergency: no máximo 2 segundos
```

O daemon continua coletando normalmente. A redução é apenas na UI e no IPC visual.

Ao reabrir:

* solicitar snapshot atual;
* solicitar apenas histórico bounded recente;
* não tentar reproduzir todos os eventos perdidos;
* reconstruir gráficos sem duplicação.

# 3. Separar UI e daemon de verdade

A UI deve funcionar apenas como cliente.

Ela não deve manter localmente:

* policy engine;
* cálculo de `memory.low`;
* árvore completa de processos;
* journal;
* telemetria ilimitada;
* histórico da sessão inteira.

O daemon continua sendo autoridade para:

* lifecycle;
* sessão ativa;
* presets;
* telemetria;
* rollback;
* relatórios;
* memory.low.

Fechar ou matar a UI não pode afetar a sessão.

# 4. Tray sem suporte

AppIndicator pode não estar disponível em alguns desktops.

Implementar fallback:

* detectar suporte;
* não falhar ao iniciar;
* manter comportamento normal de janela;
* mostrar aviso em Diagnóstico;
* permitir configurar “fechar mantém daemon” mesmo sem tray.

Testar em KDE e ambientes GTK quando disponíveis.

# 5. Perfil Sober/Roblox

Criar perfil interno versionado:

```toml
id = "sober-roblox"
name = "Sober / Roblox"
version = 1

[detection]
flatpak_app_id = "org.vinegarhq.Sober"
use_cgroup_membership = true
use_process_tree_fallback = true

[defaults]
preset = "balanced"
sampling_interval_ms = 1000
allow_experimental_memory_low = false

[memory]
initial_low_mb = 256
maximum_low_mb = 512
system_reserve_mb = 1536
desktop_reserve_mb = 512
safety_margin_mb = 512
```

Os valores são iniciais e conservadores, não universais.

## Detecção

Prioridade:

1. detectar execução pelo Flatpak ID `org.vinegarhq.Sober`;
2. localizar o cgroup da aplicação Flatpak;
3. identificar o processo real e descendentes;
4. confirmar UID;
5. usar membership do cgroup como fonte principal;
6. usar nomes de processo apenas como fallback diagnóstico.

Não depender exclusivamente de nomes como `sober`, `Roblox` ou wrappers do Flatpak.

A UI deve mostrar:

```text
Perfil detectado: Sober / Roblox
Origem: Flatpak
Confiança: alta/média/baixa
Processo principal: ...
Processos associados: ...
```

Nunca iniciar Active apenas por detecção automática.

# 6. Fluxo Sober

Quando Sober for detectado:

1. sugerir perfil Sober;
2. iniciar em Balanced/Simulate;
3. coletar baseline inicial;
4. mostrar plano de proteção;
5. permitir Experimental apenas manualmente;
6. limitar primeiro teste a 256 MiB;
7. registrar relatório específico da sessão.

O perfil deve acompanhar:

* memória do cgroup;
* `MemAvailable`;
* swap;
* PSI global e do cgroup;
* major faults;
* processos tardios;
* mudanças de cgroup;
* OOM;
* uso do Fenrir;
* memory.low aplicado e restaurado.

# 7. Perfis por memória da máquina

Adicionar recomendações conservadoras, sem aplicação automática.

## VM 2 GiB

* modo padrão: Safe;
* Balanced permitido;
* Experimental bloqueado por padrão;
* interface deve recomendar ficar oculta;
* reduzir histórico visual;
* aumentar reserva proporcional do sistema;
* alertar que 2 GiB pode ser insuficiente para Sober/Roblox e desktop.

## VM 4 GiB

* modo padrão: Balanced;
* Experimental manual limitado a 256 MiB;
* UI oculta durante jogo;
* monitorar swap e PSI agressivamente.

## VM 8 GiB

* modo padrão: Balanced;
* Experimental manual entre 256 e 512 MiB;
* manter reservas do desktop e sistema;
* nunca usar toda memória disponível como proteção.

O backend deve calcular o plano real. Esses perfis apenas definem limites e defaults.

# 8. CPUs limitadas

Para VMs com 2 ou 4 CPUs:

* evitar polling excessivo;
* limitar frequência dos gráficos;
* não criar workers com base irrestrita no número de CPUs;
* manter collectors supervisionados;
* medir tempo de scan;
* reduzir trabalho visual com janela oculta;
* não alterar nice ou scheduler automaticamente.

Criar diagnóstico para avisar quando:

* scans ultrapassarem o intervalo;
* CPU do daemon estiver alta;
* fila começar a acumular;
* UI estiver consumindo recursos desproporcionais.

# 9. Matriz de testes em VM

Preparar script e documentação para:

```text
2 GiB RAM / 2 CPUs
4 GiB RAM / 2 CPUs
4 GiB RAM / 4 CPUs
8 GiB RAM / 2 CPUs
8 GiB RAM / 4 CPUs
```

Para cada ambiente, testar:

1. daemon sem UI;
2. UI aberta;
3. UI oculta na bandeja;
4. Sober aberto sem sessão;
5. Sober em Safe;
6. Sober em Balanced;
7. Experimental, apenas quando permitido;
8. fechamento e reabertura da UI;
9. término do Sober;
10. rollback e relatório.

Registrar:

* RSS da UI aberta e oculta;
* RSS do daemon;
* CPU média e pico;
* FDs;
* filas;
* frequência real de polling;
* MemAvailable;
* swap;
* PSI;
* OOM;
* tempo de resposta da bandeja;
* rollback;
* processos órfãos.

# 10. Meta de consumo

Objetivos iniciais:

* daemon abaixo de 15 MiB RSS;
* daemon abaixo de 2% de CPU em uso normal, quando possível;
* nenhuma fila saturada;
* FDs estáveis;
* UI oculta sem crescimento contínuo;
* polling visual reduzido comprovadamente;
* nenhum gráfico atualizando com janela oculta.

O RSS do WebKitGTK pode não cair imediatamente ao ocultar. O critério principal é:

* estabilidade;
* queda de CPU;
* ausência de trabalho visual;
* possibilidade de encerrar completamente a UI e manter daemon.

Adicionar ação:

```text
Encerrar interface e manter proteção
```

Essa ação deve fechar totalmente o processo Tauri, mantendo daemon e sessão.

# 11. Inicialização

Adicionar preferências:

* iniciar daemon no login;
* iniciar UI no login;
* iniciar UI oculta na bandeja;
* abrir UI apenas quando houver alerta;
* não iniciar nada automaticamente.

Não habilitar opções sem consentimento explícito.

Quando a policy entrar em `Critical` ou `Emergency`, permitir notificação desktop leve, com rate limit.

# 12. Relatório de validação

Criar relatório comparativo por VM:

```text
docs/vm-validation/
├── 2gib-2cpu.md
├── 4gib-2cpu.md
├── 4gib-4cpu.md
├── 8gib-2cpu.md
└── 8gib-4cpu.md
```

Criar também um relatório do perfil:

```text
docs/profiles/sober-roblox.md
```

O relatório deve separar:

* Safe;
* Balanced;
* Experimental;
* UI aberta;
* UI oculta;
* UI encerrada com daemon ativo.

# Testes obrigatórios

Adicionar testes para:

* fechar janela e manter tray;
* reabrir pelo tray;
* sair completamente;
* UI encerrada com daemon ativo;
* sessão sobrevivendo à morte da UI;
* polling reduzido quando oculta;
* gráficos pausados;
* histórico reconstruído sem duplicação;
* tray indisponível;
* detecção por Flatpak ID;
* cgroup do Sober;
* detecção de processo tardio;
* falso positivo por nome;
* perfil 2/4/8 GiB;
* Active bloqueado em 2 GiB;
* limite de 256 MiB;
* relatório da sessão Sober;
* notificação com rate limit.

# Critérios de aceite

O marco estará concluído quando:

1. fechar a janela enviar a UI para a bandeja;
2. o daemon continuar funcionando;
3. a sessão sobreviver ao encerramento completo da UI;
4. polling e gráficos forem pausados quando ocultos;
5. houver opção para encerrar UI e manter daemon;
6. tray tiver fallback seguro;
7. Sober for detectado pelo Flatpak/cgroup;
8. perfil Sober iniciar em Balanced/Simulate;
9. Experimental continuar manual;
10. perfis de 2, 4 e 8 GiB estiverem implementados;
11. matriz de VM estiver documentada;
12. consumo aberto/oculto/encerrado for medido;
13. nenhum novo controle de memória for adicionado.

# Validação

Backend:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
git diff --check
```

Frontend:

```bash
cd ui
npm run type-check
npm run lint
npm run test
npm run build
npm run tauri build
```

Teste manual:

1. iniciar daemon;
2. abrir UI;
3. fechar para bandeja;
4. confirmar redução de polling;
5. reabrir;
6. iniciar Sober;
7. confirmar perfil detectado;
8. iniciar Balanced;
9. fechar totalmente a UI mantendo daemon;
10. jogar;
11. reabrir UI;
12. encerrar Sober;
13. confirmar rollback e relatório.

# Entrega esperada

Apresente:

1. implementação da bandeja;
2. comportamento ao fechar;
3. redução real de trabalho da UI;
4. consumo aberta, oculta e encerrada;
5. fallback sem tray;
6. detecção do Sober;
7. perfil Sober;
8. perfis 2/4/8 GiB;
9. matriz de testes;
10. relatórios;
11. testes e builds;
12. limitações;
13. riscos encontrados.

Modifique efetivamente o repositório. Não implementar novos controles de memória.
