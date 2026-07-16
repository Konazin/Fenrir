# Perfil Sober / Roblox v1

Fonte versionada: `profiles/sober-roblox.toml`.

## Detecção

O daemon procura primeiro o Flatpak ID exato `org.vinegarhq.Sober` no comando estruturado do launcher ou no cgroup da aplicação. Um cgroup Flatpak produz confiança alta; ID no launcher produz confiança média. Todos os processos no mesmo cgroup/subcgroup são associados, inclusive processos tardios vistos na próxima descoberta.

Nomes contendo `sober` ou `roblox` isoladamente produzem somente diagnóstico de confiança baixa, com `auto_suggest = false`. Portanto um wrapper com nome parecido não seleciona preset nem habilita Active.

## Defaults conservadores

- Balanced/Simulate, amostragem do daemon em 1 s;
- Experimental desabilitado pelo perfil; continua possível apenas pelo fluxo manual global e pelos gates existentes;
- primeiro passo de `memory.low`: 256 MiB; teto do perfil: 512 MiB;
- reservas iniciais: sistema 1536 MiB, desktop 512 MiB, margem 512 MiB.

Esses números são ponto de partida, não promessa universal. O planner real do backend continua usando RAM, MemAvailable, swap, PSI, consumo fora do cgroup, iGPU e limites configurados.

O relatório final recebe `profile_id = "sober-roblox"` sem armazenar Flatpak command line, username, hostname ou caminhos pessoais.

## Fluxos a validar

| Estado | Esperado |
|---|---|
| Safe | observação, zero escrita |
| Balanced | baseline, recomendações e processos tardios, zero escrita |
| Experimental | somente manual, Full, opt-ins, confirmação e até 256 MiB no primeiro teste |
| UI aberta | gráficos bounded conforme tier de RAM |
| UI oculta | gráficos desmontados, eventos visuais limpos, polling 10 s (2 s sob Critical/Emergency) |
| UI encerrada | daemon, sessão, rollback e relatório continuam independentes |
