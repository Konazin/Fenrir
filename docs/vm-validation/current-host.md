# Medição comparativa do host atual

Execução de desenvolvimento em Linux 6.12, 12 CPUs lógicas, 13,5 GiB de RAM e 8,2 GiB de swap. O script coletou 10 amostras de um segundo por fase em 16 de julho de 2026. O dado bruto está em [`current-host.tsv`](current-host.tsv).

| Fase | Daemon RSS médio | Daemon CPU médio | Daemon FDs | UI principal RSS médio | UI CPU médio | UI FDs | Fila |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| daemon sem UI | 6.234 KiB | 0,040% (pico 0,100%) | 10 | — | — | — | 1 |
| UI aberta | 6.248 KiB | 0,000% | 10 | 156.214 KiB | 12,110% (pico 44,400%) | 38,4 | 1 |
| UI iniciada oculta | 6.248 KiB | 0,000% | 10 | 159.293 KiB | 14,010% (pico 79,100%) | 36,5 | 1 |
| interface encerrada | 6.248 KiB | 0,000% | 10 | — | — | — | 1 |

Esta janela curta inclui startup do WebKit e, portanto, não demonstra CPU ociosa estabilizada; o valor maior da fase oculta é um resultado observado, não uma alegação de economia. A redução já verificável é lógica: polling de 10 s, gráficos desmontados e ausência de acúmulo de histórico/eventos no frontend. Uma rodada longa deve separar os primeiros 30 s e somar a árvore de processos WebKit, pois a coluna de UI acima mede somente o processo Tauri principal. Nas quatro fases, a fila permaneceu em 1, OOM/OOM kill em 0 e o scan do snapshot teve pico de 2 ms.

O daemon permaneceu vivo e com fila estável após a saída da interface. Esta execução não substitui a matriz de VMs reais, nem valida KDE versus GTK/AppIndicator; os cinco relatórios de VM continuam marcados como pendentes até serem executados nos ambientes indicados.

## Sobrevivência da sessão e tray

Uma sessão Balanced/dry-run foi iniciada sobre um `sleep 120` descartável. A UI foi aberta com `--hidden` e morta com SIGINT; a consulta seguinte ao daemon ainda retornou `running=true`, o mesmo PID, preset Balanced e o journal da sessão. `StopRuntime` retornou `running=false` e `last_error=null`. A criação do AppIndicator ocorreu neste ambiente GTK, com apenas um aviso de depreciação emitido pela biblioteca Ayatana; clique/reabertura manual e KDE continuam pendentes por dependerem da interação e do desktop real.
